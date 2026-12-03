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
use crate::pairing::OneTimeCode;
use crate::store::PairingKey;
use crate::{DeviceError, MemoryKeyStore};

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
