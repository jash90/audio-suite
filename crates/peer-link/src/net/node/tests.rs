//! Two nodes on one machine with fake devices and in-memory key stores:
//! over loopback TCP and over the in-memory transport.

use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::device::FakeDevices;
use crate::entropy::TestEntropy;
use crate::net::transport::memory_pair;
use crate::net::BoxedEntropy;
use crate::connection::LocalPeer;
use crate::handoff::phone;
use crate::message::{DeviceEvent, PROTOCOL_VERSION};
use crate::pairing::OneTimeCode;
use crate::store::PairingKey;
use crate::{DeviceError, DeviceId, DeviceIds, MemoryKeyStore};

const KB: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x01]);
const PHONES: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
const LOW: PeerId = PeerId([0x10; 16]);
const HIGH: PeerId = PeerId([0xf0; 16]);
const WAIT: Duration = Duration::from_secs(10);

fn keyboard(connected: bool) -> DeviceInfo {
    DeviceInfo { address: KB, name: "Test Keyboard".into(), kind: DeviceKind::Hid, paired: true, connected }
}

fn headphones(connected: bool) -> DeviceInfo {
    DeviceInfo { address: PHONES, name: "Test Headphones".into(), kind: DeviceKind::Audio, paired: true, connected }
}

struct Side {
    node: Node,
    devices: Arc<FakeDevices>,
    store: Arc<MemoryKeyStore>,
}

impl Side {
    fn addr(&self) -> Vec<SocketAddr> {
        vec![SocketAddr::from(([127, 0, 0, 1], self.node.port()))]
    }
}

fn config(id: PeerId, name: &str, devices: Arc<dyn DeviceControl>, store: Arc<MemoryKeyStore>) -> NodeConfig {
    let counter = Arc::new(AtomicU64::new(u64::from(id.0[0]) * 1_000_000));
    let entropy: EntropyFactory = Arc::new(move || Box::new(TestEntropy::new(counter.fetch_add(1, Ordering::SeqCst))) as BoxedEntropy);
    let mut cfg = NodeConfig::new(store, devices, LocalPeer::new(id, name), entropy);
    // Generous handoff deadlines (the build host may be loaded), fast
    // reconnects and refreshes.
    cfg.timeouts = Timeouts { ready_ms: 20_000, release_ms: 15_000, await_released_ms: 30_000, acquire_ms: 15_000, await_taken_ms: 30_000, reclaim_ms: 15_000 };
    cfg.policy = ReconnectPolicy { first_retry_ms: 50, max_retry_ms: 400, higher_id_grace_ms: 300, ping_interval_ms: 300, dead_after_ms: 3_000 };
    cfg.refresh_ms = 200;
    cfg.connect_wait_ms = 3_000;
    cfg.tick_ms = 10;
    cfg
}

fn side_with(id: PeerId, name: &str, devices: Arc<FakeDevices>, store: Arc<MemoryKeyStore>) -> Side {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let node = Node::start(config(id, name, devices.clone(), store.clone()), listener).unwrap();
    Side { node, devices, store }
}

fn side(id: PeerId, name: &str, devices: Vec<DeviceInfo>) -> Side {
    side_with(id, name, Arc::new(FakeDevices::new(devices)), Arc::new(MemoryKeyStore::new()))
}

/// Polls `f` until it holds or `WAIT` passes.
fn eventually(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn link(side: &Side, peer: PeerId) -> Option<LinkStatus> {
    side.node.snapshot().peers.iter().find(|p| p.id == peer).map(|p| p.link)
}

fn online(side: &Side, peer: PeerId) -> bool {
    link(side, peer) == Some(LinkStatus::Online)
}

/// `shower` opens a window, `joiner` types the code.
fn pair(shower: &Side, joiner: &Side) {
    let code = shower.node.open_pairing();
    assert!(shower.node.snapshot().pairing.is_some());
    let peer = joiner.node.pair_with(&shower.addr(), &code).unwrap();
    assert_eq!(peer.id, shower.node.id());
    eventually("both sides online", || online(shower, joiner.node.id()) && online(joiner, shower.node.id()));
    assert!(shower.node.snapshot().pairing.is_none(), "the code is used up");
    assert_eq!(shower.store.peers().unwrap()[0].key, joiner.store.peers().unwrap()[0].key);
}

fn remote(side: &Side, peer: PeerId, address: DeviceAddress) -> Option<RemoteDevice> {
    side.node.snapshot().peers.iter().find(|p| p.id == peer).and_then(|p| p.devices.get(&address).copied())
}

#[test]
fn pair_list_and_move_a_keyboard_both_ways() {
    let a = side(LOW, "Laptop", vec![keyboard(false), headphones(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true), headphones(false)]);
    pair(&b, &a);
    assert_eq!(a.node.snapshot().notice.as_deref(), Some("Paired with Desk"));
    assert_eq!(b.node.snapshot().notice.as_deref(), Some("Paired with Laptop"));

    // Each side learns where its devices are on the other.
    eventually("A sees the keyboard on B", || remote(&a, HIGH, KB) == Some(RemoteDevice { paired: true, connected: true }));
    eventually("B sees the keyboard free on A", || remote(&b, LOW, KB) == Some(RemoteDevice { paired: true, connected: false }));
    assert_eq!(a.node.snapshot().devices.len(), 2);

    // "Move to Laptop" on B.
    let id = b.node.start_handoff(LOW, KB, Plan::Give).unwrap();
    let done = b.node.wait_handoff(id, WAIT).unwrap();
    assert_eq!((done.state, done.role, done.local), (HandoffState::Done(Outcome::Moved), Role::Releaser, true));
    assert!(a.devices.is_connected(KB) && !b.devices.is_connected(KB));
    eventually("A records the incoming handoff", || {
        a.node.snapshot().handoffs.iter().any(|h| h.id == id && !h.local && h.state == HandoffState::Done(Outcome::Moved))
    });
    eventually("B sees the keyboard on A", || remote(&b, LOW, KB).is_some_and(|d| d.connected));

    // "Bring here" on B.
    let back = b.node.start_handoff(LOW, KB, Plan::Take).unwrap();
    assert_eq!(b.node.wait_handoff(back, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(!a.devices.is_connected(KB) && b.devices.is_connected(KB));
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn wrong_code_pairs_nothing_and_burns_the_code() {
    let a = side(LOW, "Laptop", vec![]);
    let b = side(HIGH, "Desk", vec![]);
    let code = b.node.open_pairing();
    let wrong = if code == "111 111" { "222222" } else { "111111" };
    assert!(a.node.pair_with(&b.addr(), wrong).is_err());
    assert!(a.node.pair_with(&b.addr(), &code).is_err(), "the code is single use");
    assert!(a.store.peers().unwrap().is_empty() && b.store.peers().unwrap().is_empty());
    eventually("B tells the user", || b.node.snapshot().notice.is_some_and(|n| n.starts_with("Pairing failed")));
    assert!(b.node.snapshot().pairing.is_none());
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn a_failed_pairing_is_reported_even_after_the_supervisor_drops_the_spent_window() {
    let b = side(HIGH, "Desk", vec![]);
    let code = b.node.open_pairing();
    let wrong = if code == "111 111" { "222222" } else { "111111" };
    // The responder takes the code on the initiator's `Hello` and then
    // waits for its SPAKE2 message. Hold that message back until the
    // supervisor has dropped the spent window from the node's state.
    let (to_b, from_a) = memory_pair();
    let mode = Mode::PairInitiator { code: OneTimeCode::parse(wrong).unwrap() };
    let mut joiner = Link::start(Box::new(to_b), LocalPeer::new(LOW, "Laptop"), mode, Box::new(TestEntropy::new(42))).unwrap();
    b.node.accept(Box::new(from_a));
    eventually("B takes the code", || b.node.snapshot().pairing.is_none());
    eventually("the supervisor drops the spent window", || b.node.inner.lock().pairing.is_none());
    assert!(joiner.establish(WAIT).is_err());
    eventually("B tells the user", || b.node.snapshot().notice.is_some_and(|n| n.starts_with("Pairing failed")));
    assert!(b.store.peers().unwrap().is_empty());
    b.node.shutdown();
}

#[test]
fn a_session_attempt_does_not_report_a_failed_pairing() {
    let (a, b) = pre_paired();
    b.node.open_pairing();
    // A session handshake that fails (the initiator expects someone else)
    // leaves the pairing window and the notice alone.
    let (to_b, from_a) = memory_pair();
    let stranger = PeerRecord { id: PeerId([0x30; 16]), name: "Stranger".into(), key: PairingKey([9; 32]) };
    let mut link = Link::start(Box::new(to_b), LocalPeer::new(LOW, "Laptop"), Mode::SessionInitiator { expected: stranger }, Box::new(TestEntropy::new(43))).unwrap();
    b.node.accept(Box::new(from_a));
    assert!(link.establish(WAIT).is_err());
    std::thread::sleep(Duration::from_millis(100));
    let snap = b.node.snapshot();
    assert!(snap.pairing.is_some(), "the code is still unused");
    assert_eq!(snap.notice, None);
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn reconnects_after_the_peer_restarts() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    pair(&b, &a);

    // B goes away (app quit) and comes back on another port with the
    // same identity and keys.
    b.node.shutdown();
    eventually("A notices", || !online(&a, HIGH));
    let b2 = side_with(HIGH, "Desk", b.devices.clone(), b.store.clone());
    a.node.set_addresses(HIGH, b2.addr());
    eventually("A dials B again", || online(&a, HIGH) && online(&b2, LOW));

    let id = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    assert_eq!(a.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(a.devices.is_connected(KB) && !b2.devices.is_connected(KB));
    a.node.shutdown();
    b2.node.shutdown();
}

#[test]
fn the_higher_id_dials_when_only_it_knows_the_address() {
    let a = side(LOW, "Laptop", vec![]);
    let b = side(HIGH, "Desk", vec![]);
    pair(&a, &b);
    // Drop the pairing session from A's side; A has no address for B
    // (B typed the code), so only B can bring the link back.
    a.node.shutdown();
    let a2 = side_with(LOW, "Laptop", a.devices.clone(), a.store.clone());
    assert_eq!(link(&a2, HIGH), Some(LinkStatus::Offline));
    b.node.set_addresses(LOW, a2.addr());
    eventually("B dials after its grace period", || online(&a2, HIGH) && online(&b, LOW));
    a2.node.shutdown();
    b.node.shutdown();
}

#[test]
fn a_handoff_waits_for_the_session_and_fails_when_the_peer_stays_away() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    pair(&b, &a);
    b.node.shutdown();
    eventually("A notices", || !online(&a, HIGH));
    // Nothing listens there any more.
    a.node.set_addresses(HIGH, vec![SocketAddr::from(([127, 0, 0, 1], 1))]);
    let id = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    let rec = a.node.wait_handoff(id, WAIT).unwrap();
    assert_eq!(rec.state, HandoffState::Failed("could not reach Desk".into()));
    assert!(!a.devices.is_connected(KB) && b.devices.calls().is_empty());
    assert!(a.node.snapshot().peers[0].last_error.is_some());
    a.node.shutdown();
}

#[test]
fn a_device_cannot_be_moved_twice_at_once() {
    let a = side(LOW, "Laptop", vec![keyboard(true)]);
    let b = side(HIGH, "Desk", vec![keyboard(false)]);
    pair(&b, &a);
    b.node.shutdown();
    eventually("A notices", || !online(&a, HIGH));
    // The first one waits for a session, the second is refused at once.
    let first = a.node.start_handoff(HIGH, KB, Plan::Give).unwrap();
    let err = a.node.start_handoff(HIGH, KB, Plan::Give).unwrap_err();
    assert!(err.contains("already being moved"), "{err}");
    assert_eq!(a.node.snapshot().handoffs[0].id, first);
    // Nothing to give when it is not here.
    let c = side(PeerId([0x20; 16]), "Spare", vec![keyboard(false)]);
    pair(&a, &c);
    let err = c.node.start_handoff(LOW, KB, Plan::Give).unwrap_err();
    assert!(err.contains("not connected here"), "{err}");
    a.node.shutdown();
    c.node.shutdown();
}

#[test]
fn a_failed_take_over_rolls_back_on_the_releaser() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    a.devices.fail_connect(KB, DeviceError::Os(-1));
    pair(&b, &a);
    let id = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    assert_eq!(a.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::TakeFailed(Reason::DeviceError)));
    eventually("B rolled back", || b.node.snapshot().handoffs.iter().any(|h| h.id == id && h.state == HandoffState::Done(Outcome::RolledBack)));
    assert!(b.devices.is_connected(KB) && !a.devices.is_connected(KB));
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn with_bluetooth_off_here_nothing_is_taken_from_the_peer() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    a.devices.set_powered(false);
    pair(&b, &a);
    eventually("A sees the keyboard on B", || remote(&a, HIGH, KB).is_some_and(|d| d.connected));
    // "Bring here" on A: refused at once, the peer is never asked.
    let err = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap_err();
    assert!(err.contains("Bluetooth is off on this Mac"), "{err}");
    assert!(a.node.snapshot().handoffs.is_empty());
    // "Move to Laptop" on B: A refuses before B releases.
    let id = b.node.start_handoff(LOW, KB, Plan::Give).unwrap();
    assert_eq!(b.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::Refused(Reason::DeviceError)));
    assert!(b.devices.is_connected(KB));
    assert!(!b.devices.calls().iter().any(|c| c.starts_with("disconnect")), "B never released: {:?}", b.devices.calls());
    assert!(a.devices.calls().is_empty(), "A never tried to connect: {:?}", a.devices.calls());
    // Bluetooth on again: the move works.
    a.devices.set_powered(true);
    let back = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    assert_eq!(a.node.wait_handoff(back, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    a.node.shutdown();
    b.node.shutdown();
}

/// Connects slowly, so the link can drop between `Released` and `Taken`.
struct SlowConnect(Arc<FakeDevices>, Duration);

impl DeviceControl for SlowConnect {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        self.0.paired_devices()
    }
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        self.0.device(address)
    }
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        std::thread::sleep(self.1);
        self.0.connect(address)
    }
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        self.0.disconnect(address)
    }
}

#[test]
fn the_link_dropping_after_released_makes_the_releaser_roll_back() {
    let fake = Arc::new(FakeDevices::new([keyboard(false)]));
    let store = Arc::new(MemoryKeyStore::new());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow: Arc<dyn DeviceControl> = Arc::new(SlowConnect(fake.clone(), Duration::from_millis(1_500)));
    let a = Side { node: Node::start(config(LOW, "Laptop", slow, store.clone()), listener).unwrap(), devices: fake, store };
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    pair(&b, &a);
    let id = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    // B has released; A is still connecting when A goes away.
    eventually("B released", || !b.devices.is_connected(KB));
    a.node.shutdown();
    eventually("B rolled back", || b.node.snapshot().handoffs.iter().any(|h| h.id == id && h.state == HandoffState::Done(Outcome::RolledBack)));
    assert!(b.devices.is_connected(KB));
    b.node.shutdown();
}

#[test]
fn both_sides_claiming_one_device_end_with_one_owner() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    pair(&b, &a);
    // A pulls while B pushes the same keyboard.
    let pull = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    // On a loaded host A's request may already run on B: then B's own
    // start is refused locally, which is a valid end too.
    let pulled = a.node.wait_handoff(pull, WAIT).unwrap().state;
    let pushed = match b.node.start_handoff(LOW, KB, Plan::Give) {
        Ok(push) => b.node.wait_handoff(push, WAIT).unwrap().state,
        Err(e) if e.contains("already being moved") || e.contains("not connected here") => HandoffState::Done(Outcome::Refused(Reason::Busy)),
        Err(e) => panic!("{e}"),
    };
    let moved = [&pulled, &pushed].iter().filter(|s| ***s == HandoffState::Done(Outcome::Moved)).count();
    assert!(moved <= 1, "{pulled:?} {pushed:?}");
    // Whatever the timing, the keyboard ends on exactly one computer, and
    // the loser was told why.
    eventually("settled", || a.devices.is_connected(KB) != b.devices.is_connected(KB));
    for state in [&pulled, &pushed] {
        assert!(
            matches!(state, HandoffState::Done(Outcome::Moved | Outcome::Conflict | Outcome::Refused(Reason::Conflict | Reason::Busy | Reason::NotHolder))),
            "{state:?}"
        );
    }
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn forgetting_a_peer_closes_its_session() {
    let a = side(LOW, "Laptop", vec![]);
    let b = side(HIGH, "Desk", vec![]);
    pair(&b, &a);
    a.node.forget(HIGH).unwrap();
    assert!(a.node.snapshot().peers.is_empty() && a.store.peers().unwrap().is_empty());
    assert!(a.node.snapshot().handoffs.iter().all(|h| h.state.is_over()));
    eventually("B sees the session go", || !online(&b, LOW));
    a.node.shutdown();
    b.node.shutdown();
}

/// Paired records with one shared key, without a pairing run.
fn pre_paired() -> (Side, Side) {
    let key = PairingKey([7; 32]);
    let (sa, sb) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    sa.put_peer(&PeerRecord { id: HIGH, name: "Desk".into(), key: key.clone() }).unwrap();
    sb.put_peer(&PeerRecord { id: LOW, name: "Laptop".into(), key }).unwrap();
    let a = side_with(LOW, "Laptop", Arc::new(FakeDevices::new([headphones(false)])), sa);
    let b = side_with(HIGH, "Desk", Arc::new(FakeDevices::new([headphones(true)])), sb);
    (a, b)
}

#[test]
fn sessions_run_over_the_in_memory_transport() {
    let (a, b) = pre_paired();
    let (ta, tb) = memory_pair();
    b.node.accept(Box::new(tb));
    a.node.connect_over(HIGH, Box::new(ta)).unwrap();
    eventually("online", || online(&a, HIGH) && online(&b, LOW));
    let id = a.node.start_handoff(HIGH, PHONES, Plan::Take).unwrap();
    assert_eq!(a.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(a.devices.is_connected(PHONES) && !b.devices.is_connected(PHONES));
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn crossing_sessions_settle_on_one_and_keep_working() {
    let (a, b) = pre_paired();
    // Both dial at once over two pipes.
    let (a_out, b_in) = memory_pair();
    let (b_out, a_in) = memory_pair();
    b.node.accept(Box::new(b_in));
    a.node.accept(Box::new(a_in));
    let (a2, b2) = (a.node.clone(), b.node.clone());
    let ta = std::thread::spawn(move || a2.connect_over(HIGH, Box::new(a_out)));
    let tb = std::thread::spawn(move || b2.connect_over(LOW, Box::new(b_out)));
    ta.join().unwrap().unwrap();
    tb.join().unwrap().unwrap();
    eventually("online", || online(&a, HIGH) && online(&b, LOW));
    // Give the duplicate time to close, then use the survivor.
    std::thread::sleep(Duration::from_millis(200));
    assert!(online(&a, HIGH) && online(&b, LOW));
    let id = b.node.start_handoff(LOW, PHONES, Plan::Give).unwrap();
    assert_eq!(b.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(a.devices.is_connected(PHONES));
    a.node.shutdown();
    b.node.shutdown();
}

#[test]
fn an_unknown_computer_gets_no_session() {
    let (a, _b) = pre_paired();
    // The stranger claims to know A, with a made-up key.
    let stranger_store = Arc::new(MemoryKeyStore::new());
    stranger_store.put_peer(&PeerRecord { id: LOW, name: "Laptop".into(), key: PairingKey([9; 32]) }).unwrap();
    let stranger = side_with(PeerId([0x30; 16]), "Stranger", Arc::new(FakeDevices::new([])), stranger_store);
    let (to_a, from_stranger) = memory_pair();
    a.node.accept(Box::new(from_stranger));
    assert!(stranger.node.connect_over(LOW, Box::new(to_a)).is_err());
    assert!(a.node.snapshot().peers.iter().all(|p| p.id != PeerId([0x30; 16])));
    stranger.node.shutdown();
    a.node.shutdown();
}

#[test]
fn forgetting_a_peer_ends_a_move_waiting_for_it() {
    let a = side(LOW, "Laptop", vec![keyboard(false)]);
    let b = side(HIGH, "Desk", vec![keyboard(true)]);
    pair(&b, &a);
    b.node.shutdown();
    eventually("A notices", || !online(&a, HIGH));
    a.node.set_addresses(HIGH, vec![SocketAddr::from(([127, 0, 0, 1], 1))]);
    let id = a.node.start_handoff(HIGH, KB, Plan::Take).unwrap();
    a.node.forget(HIGH).unwrap();
    assert_eq!(a.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Failed("the computer was forgotten".into()));
    a.node.shutdown();
}

#[test]
fn a_move_left_on_a_replaced_session_runs_on_its_replacement() {
    let (a, b) = pre_paired();
    let (ta, tb) = memory_pair();
    b.node.accept(Box::new(tb));
    a.node.connect_over(HIGH, Box::new(ta)).unwrap();
    eventually("online", || online(&a, HIGH) && online(&b, LOW));
    // A session that was replaced mid-handoff ends with a start it never
    // read; the replacement was adopted (and `pending` flushed) before.
    let id = HandoffId([0x77; 16]);
    a.node.inner.lock().push_record(HandoffRecord {
        id,
        peer: HIGH,
        peer_name: "Desk".into(),
        address: PHONES,
        device_name: "Test Headphones".into(),
        role: Role::Taker,
        local: true,
        state: HandoffState::Running,
    });
    let (tx, rx) = channel();
    tx.send(Command::Start { id, address: PHONES, kind: DeviceKind::Audio, plan: Plan::Take }).unwrap();
    let replaced = a.node.inner.lock().peers[&HIGH].current.as_ref().unwrap().serial + 1_000;
    a.node.inner.session_closed(HIGH, replaced, &rx);
    assert_eq!(a.node.wait_handoff(id, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(a.devices.is_connected(PHONES) && !b.devices.is_connected(PHONES));
    a.node.shutdown();
    b.node.shutdown();
}

// ---- Phone handoff (`docs/phone-handoff.md`) -----------------------------
//
// The "phone" is a raw link that speaks the version 2 messages: an iPhone
// does the same over its own peer-link client.

const PHONE: PeerId = PeerId([0x30; 16]);
const STRANGER: PeerId = PeerId([0x31; 16]);
const PHONE_KEY: [u8; 32] = [7; 32];
/// Long enough for a loaded host to get through a release with two
/// returns; short enough not to slow the tests down.
const HOLD_OFF_MS: u64 = 4_000;
/// A reconnect that has time to wait for the claim (three seconds).
const RECLAIM_OF_TESTS: u64 = 15_000;

fn timings(hold_off_ms: u64) -> phone::Timings {
    phone::Timings { hold_off_ms, poll_ms: 50 }
}

/// A Mac with `extra` devices next to the headphones, paired with a
/// "phone" under `PHONE_KEY` and with `peers` (other Macs).
fn mac_with_phone(connected: bool, hold_off_ms: u64, extra: Vec<DeviceInfo>, peers: Vec<PeerRecord>) -> (Side, PairingKey) {
    let key = PairingKey(PHONE_KEY);
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() }).unwrap();
    for peer in peers {
        store.put_peer(&peer).unwrap();
    }
    let mut devices = vec![headphones(connected)];
    devices.extend(extra);
    let devices = Arc::new(FakeDevices::new(devices));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = config(LOW, "Laptop", devices.clone(), store.clone());
    cfg.phone_timings = timings(hold_off_ms);
    let node = Node::start(cfg, listener).unwrap();
    (Side { node, devices, store }, key)
}

struct PhoneLink {
    link: Link,
    key: PairingKey,
    /// `DeviceQuery` messages: they carry an address, which a phone must
    /// never be sent.
    address_leaks: usize,
}

/// Pairs the phone with the Mac's node over TCP with the code it shows, as
/// the iPhone app will; the pairing connection stays as the first session.
fn pair_phone(mac: &Side, seed: u64) -> PhoneLink {
    let code = mac.node.open_pairing();
    let mut link = Link::connect(&mac.addr(), LocalPeer::new(PHONE, "iPhone"), Mode::PairInitiator { code: OneTimeCode::parse(&code).unwrap() }, Box::new(TestEntropy::new(seed))).unwrap();
    let (_, paired) = link.establish(WAIT).unwrap();
    assert!(paired);
    let key = link.peer().unwrap().key.clone();
    PhoneLink { link, key, address_leaks: 0 }
}

/// Opens a session to the Mac as the paired phone, over the in-memory
/// transport. `max_version` 1 plays an old build.
fn open_phone(mac: &Side, key: PairingKey, max_version: u8, seed: u64) -> PhoneLink {
    let (to_mac, from_phone) = memory_pair();
    mac.node.accept(Box::new(from_phone));
    let record = PeerRecord { id: LOW, name: "Laptop".into(), key: key.clone() };
    let mut local = LocalPeer::new(PHONE, "iPhone");
    local.max_version = max_version;
    let mut link = Link::start(Box::new(to_mac), local, Mode::SessionInitiator { expected: record }, Box::new(TestEntropy::new(seed))).unwrap();
    link.establish(WAIT).unwrap();
    PhoneLink { link, key, address_leaks: 0 }
}

impl PhoneLink {
    fn id(&self, address: DeviceAddress) -> DeviceId {
        DeviceIds::new(&self.key).id(address)
    }

    fn send(&mut self, message: &Message) {
        self.link.send(message).unwrap();
    }

    /// Reads one message. The Mac asks now and then where its devices are
    /// (`DeviceWhere`, by opaque id: a phone has none) and pings when the
    /// link is quiet. Both are answered and not reported. The version 1
    /// question, which carries an address, must not arrive.
    fn read(&mut self, timeout: Duration) -> Option<Message> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.link.recv(left).unwrap() {
                Some(Message::DeviceWhere { device }) => {
                    self.send(&Message::DeviceThere { device, paired: false, connected: false });
                }
                Some(Message::Ping { token }) => {
                    self.send(&Message::Pong { token });
                }
                // Anything that carries an address: the version 1 question
                // and answer, and the Mac-to-Mac handoff messages.
                Some(Message::DeviceQuery { .. }) | Some(Message::DeviceState { .. }) | Some(Message::TakeRequest { .. }) | Some(Message::GiveOffer { .. }) => {
                    self.address_leaks += 1;
                }
                other => return other,
            }
        }
    }

    /// What arrived since the last read, plus everything up to and
    /// including the first message `done` accepts.
    fn until(&mut self, what: &str, done: impl Fn(&Message) -> bool) -> Vec<Message> {
        let deadline = Instant::now() + WAIT;
        let mut read = Vec::new();
        loop {
            if let Some(message) = self.read(Duration::from_millis(200)) {
                let hit = done(&message);
                read.push(message);
                if hit {
                    return read;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}; read {read:?}");
        }
    }

    /// What arrives while `how_long` passes, with the Mac's questions and
    /// pings answered on the way (a link that stays silent is dropped).
    fn idle_for(&mut self, how_long: Duration) -> Vec<Message> {
        let deadline = Instant::now() + how_long;
        let mut read = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if let Some(message) = self.read(left) {
                read.push(message);
            }
        }
        read
    }

    /// What arrives within a moment.
    fn quiet(&mut self) -> Vec<Message> {
        let mut read = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(400);
        while let Some(message) = self.read(deadline.saturating_duration_since(Instant::now())) {
            read.push(message);
        }
        read
    }

    /// `ReleaseToMe` for the headphones, up to `Released`.
    fn release(&mut self, id: HandoffId) -> Vec<Message> {
        let device = self.id(PHONES);
        self.send(&Message::ReleaseToMe { id, device });
        self.until("released", |m| event_is(m, DeviceEvent::Released))
    }
}

fn event_is(message: &Message, event: DeviceEvent) -> bool {
    matches!(message, Message::DeviceEvent { event: e, .. } if *e == event)
}

/// The device events of the messages read, in order.
fn events_of(read: &[Message]) -> Vec<(DeviceEvent, Option<Reason>)> {
    read.iter().filter_map(|m| match m {
        Message::DeviceEvent { event, reason, .. } => Some((*event, *reason)),
        _ => None,
    }).collect()
}

/// Waits for handoff `id` to be over while the phone keeps answering the
/// Mac (its questions by id and its pings); returns how it ended.
fn settled(mac: &Side, phone: &mut PhoneLink, id: HandoffId) -> HandoffState {
    let deadline = Instant::now() + WAIT;
    loop {
        phone.read(Duration::from_millis(50));
        let over = mac.node.snapshot().handoffs.iter().find(|h| h.id == id && h.state.is_over()).map(|h| h.state.clone());
        if let Some(state) = over {
            return state;
        }
        assert!(Instant::now() < deadline, "the handoff did not end");
    }
}

/// How the request `id` ended on the Mac.
fn phone_done(mac: &Side, id: HandoffId) -> Option<phone::Outcome> {
    mac.node.snapshot().phone_handoffs.iter().find(|h| h.id == id).and_then(|h| h.outcome)
}

#[test]
fn a_phone_lists_the_mac_devices_by_opaque_id() {
    let mut unnamed = headphones(false);
    unnamed.address = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x03]);
    unnamed.name = String::new();
    unnamed.kind = DeviceKind::Other;
    let mut by_address = unnamed.clone();
    by_address.address = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x04]);
    by_address.name = "00:00:5e:00:53:04".into();
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![unnamed, by_address], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 71);
    assert_eq!(phone.link.version(), PROTOCOL_VERSION);
    phone.send(&Message::DeviceList);
    let read = phone.until("the list", |m| matches!(m, Message::Devices { .. }));
    let Message::Devices { problem, devices } = &read[read.len() - 1] else { panic!("{read:?}") };
    assert_eq!(*problem, None);
    let shown: Vec<(&str, DeviceKind, bool)> = devices.iter().map(|d| (d.name.as_str(), d.kind, d.connected)).collect();
    assert_eq!(shown, [("Bluetooth device", DeviceKind::Other, false), ("Bluetooth device", DeviceKind::Other, false), ("Test Headphones", DeviceKind::Audio, true)]);
    let mut ids: Vec<DeviceId> = devices.iter().map(|d| d.id).collect();
    ids.sort();
    let mut expected: Vec<DeviceId> =
        [PHONES, DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x03]), DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x04])].map(|a| phone.id(a)).to_vec();
    expected.sort();
    assert_eq!(ids, expected, "one id per paired device; two devices without a name keep their own");
    let text = format!("{read:?}");
    assert!(!text.contains("53:0"), "no address leaves the Mac: {text}");
    assert!(mac.devices.calls().is_empty(), "reading the list changes nothing");
    assert!(phone.quiet().is_empty());
    assert_eq!(phone.address_leaks, 0, "a version 2 session carries no address, not even in a device query");
    mac.node.shutdown();
}

#[test]
fn a_release_keeps_the_device_away_until_the_phone_has_it() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 72);
    let id = HandoffId([0xa1; 16]);
    let read = phone.release(id);
    assert_eq!(events_of(&read), vec![(DeviceEvent::Released, None)]);
    assert_eq!(mac.devices.calls(), vec![format!("disconnect {PHONES}")]);
    eventually("the Mac records the request", || mac.node.snapshot().phone_handoffs.iter().any(|h| h.id == id && h.outcome.is_none()));

    // The headphones page the Mac again: disconnected once more, and again.
    for _ in 0..2 {
        mac.devices.connect(PHONES).unwrap();
        let read = phone.until("kept away", |m| event_is(m, DeviceEvent::KeptAway));
        assert_eq!(events_of(&read), vec![(DeviceEvent::KeptAway, None)]);
        assert!(!mac.devices.is_connected(PHONES));
    }
    let disconnects = mac.devices.calls().iter().filter(|c| c.starts_with("disconnect")).count();
    assert_eq!(disconnects, 3);

    // The phone has them now: the hold-off ends with the report.
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: true });
    eventually("moved to the phone", || phone_done(&mac, id) == Some(phone::Outcome::MovedToPeer));
    mac.devices.connect(PHONES).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES), "nothing keeps it away any more");
    let left = phone.quiet();
    assert!(left.is_empty(), "the report is not answered: {left:?}");
    mac.node.shutdown();
}

#[test]
fn a_hold_off_ends_by_itself_when_the_phone_says_nothing() {
    let (mac, key) = mac_with_phone(true, 1_000, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 73);
    let id = HandoffId([0xa2; 16]);
    phone.release(id);
    let read = phone.until("the hold-off ended", |m| event_is(m, DeviceEvent::HoldOffEnded));
    assert_eq!(events_of(&read), vec![(DeviceEvent::HoldOffEnded, None)]);
    eventually("released without a report", || phone_done(&mac, id) == Some(phone::Outcome::Released));
    // Afterwards the Mac takes the device back by itself if it pages.
    mac.devices.connect(PHONES).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(mac.devices.is_connected(PHONES));
    let snapshot = mac.node.snapshot();
    let record = &snapshot.phone_handoffs[0];
    assert_eq!((record.peer, record.peer_name.as_str(), record.device_name.as_str(), record.request), (PHONE, "iPhone", "Test Headphones", phone::Request::Release));
    assert!(snapshot.handoffs.is_empty(), "no Mac-to-Mac handoff was involved");
    mac.node.shutdown();
}

#[test]
fn a_give_up_report_puts_the_device_back() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 74);
    let id = HandoffId([0xa3; 16]);
    phone.release(id);
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: false });
    let read = phone.until("back on the Mac", |m| event_is(m, DeviceEvent::BackOnMac));
    assert_eq!(events_of(&read), vec![(DeviceEvent::BackOnMac, None)]);
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here", || phone_done(&mac, id) == Some(phone::Outcome::BackHere));
    mac.node.shutdown();

    // The device does not answer the page: it may be connected nowhere.
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    mac.devices.fail_connect(PHONES, DeviceError::Os(-1));
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 75);
    phone.release(id);
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: false });
    let read = phone.until("nowhere", |m| event_is(m, DeviceEvent::Nowhere));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Nowhere, None)]);
    eventually("nowhere", || phone_done(&mac, id) == Some(phone::Outcome::Nowhere));
    mac.node.shutdown();
}

#[test]
fn a_take_back_connects_the_device_on_the_mac() {
    let (mac, key) = mac_with_phone(false, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 76);
    let id = HandoffId([0xb1; 16]);
    phone.send(&Message::ConnectThere { id, device: phone.id(PHONES) });
    let read = phone.until("connected", |m| event_is(m, DeviceEvent::Connected));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Connected, None)]);
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here by request", || {
        let snapshot = mac.node.snapshot();
        snapshot.phone_handoffs.iter().any(|h| h.id == id && h.request == phone::Request::Connect && h.outcome == Some(phone::Outcome::BackHere))
    });
    // Unknown id: refused before anything is touched.
    let unknown = HandoffId([0xb2; 16]);
    phone.send(&Message::ConnectThere { id: unknown, device: DeviceId([0xee; 16]) });
    let read = phone.until("unknown device", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::UnknownDevice))]);
    assert_eq!(mac.devices.calls(), vec![format!("connect {PHONES}")]);
    eventually("nothing to record for an unknown id", || mac.node.snapshot().phone_handoffs.len() == 1);
    mac.node.shutdown();

    // Not paired with the Mac.
    let (mac, key) = mac_with_phone(false, HOLD_OFF_MS, vec![], vec![]);
    mac.devices.fail_connect(PHONES, DeviceError::NotPaired);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 77);
    phone.send(&Message::ConnectThere { id, device: phone.id(PHONES) });
    let read = phone.until("not paired", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::NotPaired))]);
    assert!(!mac.devices.is_connected(PHONES));
    mac.node.shutdown();
}

#[test]
fn a_release_of_a_device_that_is_not_here_is_refused() {
    let (mac, key) = mac_with_phone(false, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 78);
    let id = HandoffId([0xa4; 16]);
    phone.send(&Message::ReleaseToMe { id, device: phone.id(PHONES) });
    let read = phone.until("not holder", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::NotHolder))]);
    eventually("failed", || phone_done(&mac, id) == Some(phone::Outcome::Failed(Reason::NotHolder)));
    assert!(mac.devices.calls().iter().all(|c| c.starts_with("disconnect")), "nothing is connected");
    assert!(!mac.devices.is_connected(PHONES));
    mac.node.shutdown();
}

#[test]
fn only_a_paired_phone_gets_to_ask() {
    let (mac, _) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    // Not paired with the Mac: no session, so no command at all.
    let (to_mac, from_stranger) = memory_pair();
    mac.node.accept(Box::new(from_stranger));
    let record = PeerRecord { id: LOW, name: "Laptop".into(), key: PairingKey([9; 32]) };
    let mut stranger = Link::start(Box::new(to_mac), LocalPeer::new(STRANGER, "Stranger"), Mode::SessionInitiator { expected: record }, Box::new(TestEntropy::new(79))).unwrap();
    assert!(stranger.establish(WAIT).is_err());
    assert!(stranger.send(&Message::ReleaseToMe { id: HandoffId([0xc1; 16]), device: DeviceId([1; 16]) }).is_err());
    std::thread::sleep(Duration::from_millis(200));
    assert!(mac.devices.calls().is_empty() && mac.devices.is_connected(PHONES));
    assert!(mac.node.snapshot().phone_handoffs.is_empty());

    // An old build: a version 1 session, which carries no phone handoff.
    let key = PairingKey(PHONE_KEY);
    let mut old = open_phone(&mac, key, 1, 80);
    assert_eq!(old.link.version(), 1);
    assert!(old.link.send(&Message::ReleaseToMe { id: HandoffId([0xc2; 16]), device: DeviceId([1; 16]) }).is_err(), "a version 1 session carries no version 2 message");
    std::thread::sleep(Duration::from_millis(200));
    assert!(mac.devices.calls().is_empty() && mac.devices.is_connected(PHONES));
    mac.node.shutdown();
}

#[test]
fn a_hold_off_outlives_its_session_and_a_new_request_supersedes_it() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![]);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 81);
    let release = HandoffId([0xa5; 16]);
    first.release(release);
    // The phone goes away (the app was suspended, the link dropped).
    first.link.close();
    drop(first);
    // The hold-off still runs on the Mac.
    mac.devices.connect(PHONES).unwrap();
    eventually("kept away after the link is gone", || !mac.devices.is_connected(PHONES));
    // Let the disconnect finish, so no device call is running.
    std::thread::sleep(Duration::from_millis(400));

    // The phone comes back and wants the device on the Mac.
    let mut second = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 82);
    let back = HandoffId([0xb3; 16]);
    second.send(&Message::ConnectThere { id: back, device: second.id(PHONES) });
    let read = second.until("connected", |m| event_is(m, DeviceEvent::Connected) || event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Connected, None)], "{read:?}");
    assert!(mac.devices.is_connected(PHONES));
    // Longer than a poll: the old session's hold-off no longer touches it.
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here", || phone_done(&mac, back) == Some(phone::Outcome::BackHere));
    eventually("the release ended", || phone_done(&mac, release).is_some());
    mac.node.shutdown();
}

#[test]
fn a_report_must_name_its_request_and_its_device() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 86);
    let id = HandoffId([0xb4; 16]);
    phone.release(id);
    // A give-up for another request, or with another device id, is ignored.
    phone.send(&Message::ReleaseReport { id: HandoffId([0xee; 16]), device: phone.id(PHONES), got: false });
    phone.send(&Message::ReleaseReport { id, device: DeviceId([0xee; 16]), got: false });
    let left = phone.quiet();
    assert!(left.is_empty(), "{left:?}");
    assert!(!mac.devices.is_connected(PHONES), "a stray report does not reconnect the device");
    assert!(mac.devices.calls().iter().all(|c| c.starts_with("disconnect")), "{:?}", mac.devices.calls());
    // The right one is answered.
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: false });
    let read = phone.until("back on the Mac", |m| event_is(m, DeviceEvent::BackOnMac));
    assert_eq!(events_of(&read), vec![(DeviceEvent::BackOnMac, None)]);
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here", || phone_done(&mac, id) == Some(phone::Outcome::BackHere));
    mac.node.shutdown();
}

#[test]
fn a_second_release_during_a_hold_off_is_busy_whatever_the_session() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![]);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 84);
    let release = HandoffId([0xa7; 16]);
    first.release(release);
    // The same phone opens a second session. The Mac keeps the newer one;
    // the hold-off of the first runs on in its thread.
    let mut second = open_phone(&mac, key, PROTOCOL_VERSION, 85);
    let deadline = Instant::now() + WAIT;
    while first.link.recv(Duration::from_millis(50)).is_ok() {
        assert!(Instant::now() < deadline, "the Mac keeps the session a newer one replaced");
    }
    // A release while the device is held off, on the other session: busy.
    let again = HandoffId([0xa8; 16]);
    second.send(&Message::ReleaseToMe { id: again, device: second.id(PHONES) });
    let read = second.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    eventually("the second request failed", || phone_done(&mac, again) == Some(phone::Outcome::Failed(Reason::Busy)));
    // The first hold-off is untouched.
    mac.devices.connect(PHONES).unwrap();
    eventually("still kept away", || !mac.devices.is_connected(PHONES));
    let disconnects = mac.devices.calls().iter().filter(|c| c.starts_with("disconnect")).count();
    assert_eq!(disconnects, 2);
    assert!(phone_done(&mac, release).is_none());
    std::thread::sleep(Duration::from_millis(300));
    // A take-back ends it, and connects the device.
    let back = HandoffId([0xa9; 16]);
    second.send(&Message::ConnectThere { id: back, device: second.id(PHONES) });
    let read = second.until("connected", |m| event_is(m, DeviceEvent::Connected) || event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Connected, None)], "{read:?}");
    assert!(mac.devices.is_connected(PHONES));
    eventually("the release ended", || phone_done(&mac, release) == Some(phone::Outcome::Interrupted));
    mac.node.shutdown();
}

#[test]
fn a_give_up_report_on_a_new_session_reconnects_the_device() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![]);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 87);
    let release = HandoffId([0xba; 16]);
    first.release(release);
    // The phone's link drops; the headphones come back and are sent away.
    first.link.close();
    drop(first);
    mac.devices.connect(PHONES).unwrap();
    eventually("kept away after the link is gone", || !mac.devices.is_connected(PHONES));
    std::thread::sleep(Duration::from_millis(300));

    // The phone is back and says it gave up, on the new session.
    let mut second = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 88);
    second.send(&Message::ReleaseReport { id: release, device: second.id(PHONES), got: false });
    let read = second.until("back on the Mac", |m| event_is(m, DeviceEvent::BackOnMac));
    assert_eq!(events_of(&read), vec![(DeviceEvent::BackOnMac, None)]);
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here", || phone_done(&mac, release) == Some(phone::Outcome::BackHere));
    // No more re-disconnects, past a poll and beyond.
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES));
    assert_eq!(mac.devices.calls().iter().filter(|c| c.starts_with("disconnect")).count(), 2);

    // A report for another request, or another device, is still ignored.
    let stray = HandoffId([0xbb; 16]);
    second.send(&Message::ReleaseReport { id: stray, device: second.id(PHONES), got: false });
    let left = second.quiet();
    assert!(left.is_empty(), "{left:?}");
    assert!(phone_done(&mac, stray).is_none());
    mac.node.shutdown();
}

#[test]
fn a_got_report_on_a_new_session_ends_the_hold_off_as_moved() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![]);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 89);
    let release = HandoffId([0xbc; 16]);
    first.release(release);
    first.link.close();
    drop(first);
    std::thread::sleep(Duration::from_millis(300));
    let mut second = open_phone(&mac, key, PROTOCOL_VERSION, 90);
    second.send(&Message::ReleaseReport { id: release, device: second.id(PHONES), got: true });
    eventually("moved to the phone", || phone_done(&mac, release) == Some(phone::Outcome::MovedToPeer));
    // The hold-off ended: the device may connect here again and stays.
    mac.devices.connect(PHONES).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES));
    assert!(second.quiet().is_empty(), "the phone knows; nothing is sent");
    mac.node.shutdown();
}

/// Disconnects slowly, so a call is still running when another session
/// asks for the device. `started` counts the calls that began.
struct SlowDisconnect {
    inner: Arc<FakeDevices>,
    started: Arc<AtomicU64>,
    delay: Duration,
}

impl DeviceControl for SlowDisconnect {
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
        self.started.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.inner.disconnect(address)
    }
}

#[test]
fn a_return_disconnect_holds_the_device_claim() {
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let started = Arc::new(AtomicU64::new(0));
    let key = PairingKey(PHONE_KEY);
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() }).unwrap();
    let slow = Arc::new(SlowDisconnect { inner: fake.clone(), started: started.clone(), delay: Duration::from_millis(3_000) });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = config(LOW, "Laptop", slow, store);
    cfg.phone_timings = timings(HOLD_OFF_MS);
    let mac = Side { node: Node::start(cfg, listener).unwrap(), devices: fake, store: Arc::new(MemoryKeyStore::new()) };
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 91);
    let release = HandoffId([0xbd; 16]);
    // The first disconnect takes a while too; the Mac answers when it is done.
    first.send(&Message::ReleaseToMe { id: release, device: first.id(PHONES) });
    let read = first.until("released", |m| event_is(m, DeviceEvent::Released));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Released, None)]);
    assert_eq!(started.load(Ordering::SeqCst), 1);
    // The headphones page back: the re-disconnect is running when the
    // phone, on a newer session, asks for the device back.
    mac.devices.connect(PHONES).unwrap();
    eventually("the re-disconnect started", || started.load(Ordering::SeqCst) == 2);
    let mut second = open_phone(&mac, key, PROTOCOL_VERSION, 92);
    let back = HandoffId([0xbe; 16]);
    second.send(&Message::ConnectThere { id: back, device: second.id(PHONES) });
    let read = second.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))], "{read:?}");
    eventually("refused as busy", || phone_done(&mac, back) == Some(phone::Outcome::Failed(Reason::Busy)));
    mac.node.shutdown();
}

/// A Mac whose disconnects take three seconds, the headphones, and the
/// paired phone: the re-disconnect of a hold-off is then still running
/// when a second session of the phone reports the release as given up.
fn mac_with_slow_disconnect(reclaim_ms: u64) -> (Side, PairingKey, Arc<AtomicU64>) {
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let started = Arc::new(AtomicU64::new(0));
    let key = PairingKey(PHONE_KEY);
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() }).unwrap();
    let slow = Arc::new(SlowDisconnect { inner: fake.clone(), started: started.clone(), delay: Duration::from_millis(3_000) });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = config(LOW, "Laptop", slow, store);
    cfg.phone_timings = timings(HOLD_OFF_MS);
    cfg.timeouts.reclaim_ms = reclaim_ms;
    let node = Node::start(cfg, listener).unwrap();
    (Side { node, devices: fake, store: Arc::new(MemoryKeyStore::new()) }, key, started)
}

#[test]
fn a_rollback_that_waits_for_the_claim_runs_once_it_is_free() {
    let (mac, key, started) = mac_with_slow_disconnect(RECLAIM_OF_TESTS);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 94);
    let release = HandoffId([0xc1; 16]);
    first.send(&Message::ReleaseToMe { id: release, device: first.id(PHONES) });
    first.until("released", |m| event_is(m, DeviceEvent::Released));
    // The headphones page back: the re-disconnect runs (and holds the
    // device) when the phone gives up on a newer session.
    mac.devices.connect(PHONES).unwrap();
    eventually("the re-disconnect started", || started.load(Ordering::SeqCst) == 2);
    let mut second = open_phone(&mac, key, PROTOCOL_VERSION, 95);
    second.send(&Message::ReleaseReport { id: release, device: second.id(PHONES), got: false });
    let read = second.until("back on the Mac", |m| event_is(m, DeviceEvent::BackOnMac) || event_is(m, DeviceEvent::Nowhere));
    assert_eq!(events_of(&read), vec![(DeviceEvent::BackOnMac, None)], "the reconnect waited for the re-disconnect, then ran: {read:?}");
    assert!(mac.devices.is_connected(PHONES));
    // The release, the page-back the test makes, the re-disconnect, and
    // the reconnect once, after the re-disconnect.
    assert_eq!(mac.devices.calls(), vec![format!("disconnect {PHONES}"), format!("connect {PHONES}"), format!("disconnect {PHONES}"), format!("connect {PHONES}")]);
    eventually("back here", || phone_done(&mac, release) == Some(phone::Outcome::BackHere));
    mac.node.shutdown();
}

#[test]
fn a_rollback_that_waits_too_long_is_reported_nowhere_and_never_runs() {
    let (mac, key, started) = mac_with_slow_disconnect(500);
    let mut first = open_phone(&mac, key.clone(), PROTOCOL_VERSION, 96);
    let release = HandoffId([0xc2; 16]);
    first.send(&Message::ReleaseToMe { id: release, device: first.id(PHONES) });
    first.until("released", |m| event_is(m, DeviceEvent::Released));
    mac.devices.connect(PHONES).unwrap();
    eventually("the re-disconnect started", || started.load(Ordering::SeqCst) == 2);
    let mut second = open_phone(&mac, key, PROTOCOL_VERSION, 97);
    second.send(&Message::ReleaseReport { id: release, device: second.id(PHONES), got: false });
    // Half a second of waiting is the reconnect's whole budget.
    let read = second.until("nowhere", |m| event_is(m, DeviceEvent::Nowhere));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Nowhere, None)]);
    eventually("nowhere", || phone_done(&mac, release) == Some(phone::Outcome::Nowhere));
    // The claim frees three seconds later: the given-up reconnect is not
    // run after all, and nothing more is said.
    // Three and a half seconds: the claim frees, the given-up reconnect
    // is not run after all, and nothing more is said.
    let left = second.idle_for(Duration::from_millis(3_500));
    assert!(left.is_empty(), "{left:?}");
    assert!(!mac.devices.is_connected(PHONES));
    // The release, the page-back the test makes, the re-disconnect.
    assert_eq!(mac.devices.calls(), vec![format!("disconnect {PHONES}"), format!("connect {PHONES}"), format!("disconnect {PHONES}")]);
    mac.node.shutdown();
}

#[test]
fn a_request_sent_twice_under_the_same_id_is_busy_and_the_first_one_runs_on() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 98);
    let id = HandoffId([0xc3; 16]);
    phone.release(id);
    eventually("the Mac records the request", || mac.node.snapshot().phone_handoffs.iter().any(|h| h.id == id));
    // Sent again while the device is held off: refused, and the first
    // request's record stays as it is.
    phone.send(&Message::ReleaseToMe { id, device: phone.id(PHONES) });
    let read = phone.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    std::thread::sleep(Duration::from_millis(300));
    let snapshot = mac.node.snapshot();
    let records: Vec<&PhoneHandoffRecord> = snapshot.phone_handoffs.iter().filter(|h| h.id == id).collect();
    assert_eq!(records.len(), 1, "one record for the id");
    assert_eq!(records[0].outcome, None, "still running: the refusal did not end it");
    // The first request ends as it really did.
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: true });
    eventually("moved to the phone", || phone_done(&mac, id) == Some(phone::Outcome::MovedToPeer));
    assert_eq!(mac.node.snapshot().phone_handoffs.len(), 1, "the repeated request left no record of its own");
    mac.node.shutdown();
}

#[test]
fn forgetting_the_phone_ends_its_hold_off() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 99);
    let release = HandoffId([0xc4; 16]);
    phone.release(release);
    eventually("the Mac records the request", || phone_done(&mac, release).is_none() && !mac.node.snapshot().phone_handoffs.is_empty());
    // Forgetting the phone withdraws its consent: it no longer keeps the
    // device away from this computer.
    mac.node.forget(PHONE).unwrap();
    mac.devices.connect(PHONES).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(mac.devices.is_connected(PHONES), "the device is not struck any more");
    assert_eq!(mac.devices.calls().iter().filter(|c| c.starts_with("disconnect")).count(), 1);
    eventually("interrupted", || phone_done(&mac, release) == Some(phone::Outcome::Interrupted));
    assert_eq!(phone.address_leaks, 0);
}

#[test]
fn forgetting_the_phone_during_its_release_still_ends_the_hold_off() {
    // The disconnect of the release takes three seconds on this Mac; the
    // phone is forgotten while it runs. The hold-off it would start must
    // not begin: a forgotten peer may not keep devices away.
    let (mac, key, started) = mac_with_slow_disconnect(RECLAIM_OF_TESTS);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 103);
    let release = HandoffId([0xc9; 16]);
    phone.send(&Message::ReleaseToMe { id: release, device: phone.id(PHONES) });
    eventually("the disconnect started", || started.load(Ordering::SeqCst) == 1);
    mac.node.forget(PHONE).unwrap();
    eventually("the disconnect finished", || !mac.devices.is_connected(PHONES));
    eventually("interrupted", || phone_done(&mac, release) == Some(phone::Outcome::Interrupted));
    mac.devices.connect(PHONES).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(mac.devices.is_connected(PHONES), "not kept away for a forgotten phone");
    assert_eq!(mac.devices.calls().iter().filter(|c| c.starts_with("disconnect")).count(), 1);
    // Paired again, the same phone may keep a device away.
    let mut phone = pair_phone(&mac, 104);
    let again = HandoffId([0xca; 16]);
    phone.release(again);
    assert!(!mac.devices.is_connected(PHONES));
    mac.devices.connect(PHONES).unwrap();
    phone.until("kept away", |m| event_is(m, DeviceEvent::KeptAway));
    assert!(!mac.devices.is_connected(PHONES));
    eventually("released, not interrupted", || phone_done(&mac, again).is_none());
    mac.node.shutdown();
}

#[test]
fn a_request_refused_by_the_machine_is_recorded_as_over() {
    // A Mac whose disconnects take three seconds: the first release's call
    // is still running when the phone sends more requests for the same
    // device on the same session, which owns the claim.
    let (mac, key, started) = mac_with_slow_disconnect(RECLAIM_OF_TESTS);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 100);
    let device = phone.id(PHONES);
    let first = HandoffId([0xc5; 16]);
    phone.send(&Message::ReleaseToMe { id: first, device });
    eventually("the disconnect started", || started.load(Ordering::SeqCst) == 1);

    let second = HandoffId([0xc6; 16]);
    phone.send(&Message::ReleaseToMe { id: second, device });
    let read = phone.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    eventually("the second release is over", || phone_done(&mac, second) == Some(phone::Outcome::Failed(Reason::Busy)));

    let third = HandoffId([0xc7; 16]);
    phone.send(&Message::ConnectThere { id: third, device });
    let read = phone.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    eventually("the take-back is over", || phone_done(&mac, third) == Some(phone::Outcome::Failed(Reason::Busy)));

    // The first request runs on to its end.
    let read = phone.until("released", |m| event_is(m, DeviceEvent::Released));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Released, None)]);
    assert!(phone_done(&mac, first).is_none(), "still holding off");
    phone.send(&Message::ReleaseReport { id: first, device, got: true });
    eventually("moved to the phone", || phone_done(&mac, first) == Some(phone::Outcome::MovedToPeer));
    let snapshot = mac.node.snapshot();
    assert_eq!(snapshot.phone_handoffs.len(), 3, "one record per request, each with its end");
    assert!(snapshot.phone_handoffs.iter().all(|h| h.outcome.is_some()));
    mac.node.shutdown();
}

#[test]
fn a_mac_to_mac_handoff_toward_a_phone_is_refused_before_any_address_leaves() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 101);
    // The phone is paired, so the Devices tab offers "Move to <phone>";
    // a phone has no devices, and says so by id. The phone keeps
    // answering the Mac while the handoff waits for that answer.
    let given = mac.node.start_handoff(PHONE, PHONES, Plan::Give).unwrap();
    let state = settled(&mac, &mut phone, given);
    assert_eq!(state, HandoffState::Done(Outcome::Refused(Reason::NotPaired)), "the phone is not paired with the device");
    let taken = mac.node.start_handoff(PHONE, PHONES, Plan::Take).unwrap();
    let state = settled(&mac, &mut phone, taken);
    assert_eq!(state, HandoffState::Done(Outcome::Refused(Reason::NotHolder)));
    // The phone was asked by id only, and answered.
    let left = phone.quiet();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(phone.address_leaks, 0, "no GiveOffer, TakeRequest or DeviceQuery reached the phone");
    assert!(mac.devices.is_connected(PHONES) && mac.devices.calls().is_empty());
    mac.node.shutdown();
}

#[test]
fn a_repeated_request_id_after_its_first_run_keeps_the_first_record() {
    let (mac, key) = mac_with_phone(true, HOLD_OFF_MS, vec![], vec![]);
    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 102);
    let id = HandoffId([0xc8; 16]);
    phone.release(id);
    phone.send(&Message::ReleaseReport { id, device: phone.id(PHONES), got: true });
    eventually("moved to the phone", || phone_done(&mac, id) == Some(phone::Outcome::MovedToPeer));
    // The headphones are on this Mac again (the user put them back) and
    // the phone sends the same id once more: refused, nothing runs, and
    // the record keeps its end.
    mac.devices.connect(PHONES).unwrap();
    phone.send(&Message::ReleaseToMe { id, device: phone.id(PHONES) });
    let read = phone.until("busy", |m| event_is(m, DeviceEvent::Failed));
    assert_eq!(events_of(&read), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES), "no second disconnect for a used id");
    assert_eq!(phone_done(&mac, id), Some(phone::Outcome::MovedToPeer));
    assert_eq!(mac.node.snapshot().phone_handoffs.len(), 1);
    mac.node.shutdown();
}

#[test]
fn a_mac_to_mac_handoff_over_a_version_1_link_ends_a_phone_hold_off() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![PeerRecord { id: HIGH, name: "Desk".into(), key: PairingKey(PHONE_KEY) }]);
    // A Desk Mac that still speaks version 1.
    let desk_store = Arc::new(MemoryKeyStore::new());
    desk_store.put_peer(&PeerRecord { id: LOW, name: "Laptop".into(), key: PairingKey(PHONE_KEY) }).unwrap();
    let desk_devices = Arc::new(FakeDevices::new([headphones(false)]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = config(HIGH, "Desk", desk_devices.clone(), desk_store.clone());
    cfg.local.max_version = 1;
    let desk = Side { node: Node::start(cfg, listener).unwrap(), devices: desk_devices, store: desk_store };
    mac.node.set_addresses(HIGH, desk.addr());
    desk.node.set_addresses(LOW, mac.addr());
    eventually("online", || online(&mac, HIGH) && online(&desk, LOW));

    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 93);
    let release = HandoffId([0xbf; 16]);
    phone.release(release);
    desk.devices.connect(PHONES).unwrap();
    let given = desk.node.start_handoff(LOW, PHONES, Plan::Give).unwrap();
    assert_eq!(desk.node.wait_handoff(given, WAIT).unwrap().state, HandoffState::Done(Outcome::Moved));
    assert!(mac.devices.is_connected(PHONES));
    // The hold-off ended with the handoff, although that session speaks
    // version 1: it would have struck by now.
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES));
    let read = phone.until("the hold-off ended", |m| event_is(m, DeviceEvent::HoldOffEnded));
    assert_eq!(events_of(&read), vec![(DeviceEvent::HoldOffEnded, None)]);
    eventually("the release ended", || phone_done(&mac, release) == Some(phone::Outcome::Interrupted));
    mac.node.shutdown();
    desk.node.shutdown();
}

#[test]
fn a_mac_to_mac_handoff_ends_a_phone_hold_off() {
    let (mac, key) = mac_with_phone(true, 6_000, vec![], vec![PeerRecord { id: HIGH, name: "Desk".into(), key: PairingKey(PHONE_KEY) }]);
    // A second Mac, paired with the first (the pairing run of pre_paired).
    let desk_store = Arc::new(MemoryKeyStore::new());
    desk_store.put_peer(&PeerRecord { id: LOW, name: "Laptop".into(), key: PairingKey(PHONE_KEY) }).unwrap();
    let desk_devices = Arc::new(FakeDevices::new([headphones(false)]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let desk = Side { node: Node::start(config(HIGH, "Desk", desk_devices.clone(), desk_store.clone()), listener).unwrap(), devices: desk_devices, store: desk_store };
    mac.node.set_addresses(HIGH, desk.addr());
    desk.node.set_addresses(LOW, mac.addr());
    eventually("online", || online(&mac, HIGH) && online(&desk, LOW));

    let mut phone = open_phone(&mac, key, PROTOCOL_VERSION, 83);
    let release = HandoffId([0xa6; 16]);
    phone.release(release);
    // The headphones turn up on the Desk Mac by themselves and are given
    // to the Laptop, which still holds them off.
    desk.devices.connect(PHONES).unwrap();
    let given = desk.node.start_handoff(LOW, PHONES, Plan::Give).unwrap();
    let state = desk.node.wait_handoff(given, WAIT).unwrap().state;
    assert_eq!(state, HandoffState::Done(Outcome::Moved));
    assert!(mac.devices.is_connected(PHONES));
    // The hold-off ended with the handoff; it would have struck by now.
    std::thread::sleep(Duration::from_millis(400));
    assert!(mac.devices.is_connected(PHONES));
    let read = phone.until("the hold-off ended", |m| event_is(m, DeviceEvent::HoldOffEnded));
    assert_eq!(events_of(&read), vec![(DeviceEvent::HoldOffEnded, None)]);
    eventually("the release ended", || phone_done(&mac, release) == Some(phone::Outcome::Interrupted));
    mac.node.shutdown();
    desk.node.shutdown();
}
