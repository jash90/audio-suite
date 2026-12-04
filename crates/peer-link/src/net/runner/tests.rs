//! The session runner driven by hand over in-memory links, with a clock
//! the test sets: calls that wait for the device claim, peer messages
//! that arrive faster than a device-list read, and a Mac-to-Mac handoff
//! that asks by id before any address leaves.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::super::transport::memory_pair;
use super::*;
use crate::connection::LocalPeer;
use crate::device::FakeDevices;
use crate::entropy::TestEntropy;
use crate::net::BoxedEntropy;
use crate::store::PairingKey;
use crate::{Mode, PeerRecord};

const MAC: PeerId = PeerId([0x10; 16]);
const PHONE: PeerId = PeerId([0x30; 16]);
const X: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x0a]);
const KEY: [u8; 32] = [7; 32];

fn headphones(connected: bool) -> DeviceInfo {
    DeviceInfo { address: X, name: "Test Headphones".into(), kind: DeviceKind::Audio, paired: true, connected }
}

fn request(n: u8) -> HandoffId {
    HandoffId([n; 16])
}

fn timeouts() -> Timeouts {
    Timeouts { release_ms: 1_000, acquire_ms: 2_000, reclaim_ms: 2_000, ..Timeouts::default() }
}

fn disconnects_of(fake: &FakeDevices) -> usize {
    fake.calls().iter().filter(|c| *c == &format!("disconnect {X}")).count()
}

/// The clock of the runners: what the test set, plus real time since.
#[derive(Clone)]
struct Clock(Arc<(AtomicU64, Instant)>);

impl Default for Clock {
    fn default() -> Self {
        Clock(Arc::new((AtomicU64::new(0), Instant::now())))
    }
}

impl Clock {
    fn now(&self) -> Now {
        let inner = self.0.clone();
        Arc::new(move || inner.0.load(Ordering::SeqCst) + inner.1.elapsed().as_millis() as u64)
    }
    fn advance(&self, ms: u64) {
        self.0 .0.fetch_add(ms, Ordering::SeqCst);
    }
}

/// One session of the Mac with the phone: the runner and the phone's end
/// of the link. Several rigs share the claims and the hold-offs, as the
/// sessions of a node do.
struct Rig {
    runner: Runner,
    phone: Link,
    devices: Arc<FakeDevices>,
}

fn shared_tables() -> (DeviceClaims, HoldOffs) {
    (DeviceClaims::new(), HoldOffs::new())
}

fn rig(seed: u64, owner: u64, devices: Arc<dyn DeviceControl>, fake: Arc<FakeDevices>, claims: &DeviceClaims, holdoffs: &HoldOffs, clock: &Clock) -> Rig {
    let key = PairingKey(KEY);
    let mac_record_on_phone = PeerRecord { id: MAC, name: "Mac".into(), key: key.clone() };
    let phone_record_on_mac = PeerRecord { id: PHONE, name: "iPhone".into(), key };
    let (to_phone, to_mac) = memory_pair();
    let mut phone = Link::start(Box::new(to_phone), LocalPeer::new(PHONE, "iPhone"), Mode::SessionInitiator { expected: mac_record_on_phone }, Box::new(TestEntropy::new(seed)) as BoxedEntropy).unwrap();
    let mut mac = Link::start(Box::new(to_mac), LocalPeer::new(MAC, "Mac"), Mode::Responder { window: None, known: vec![phone_record_on_mac] }, Box::new(TestEntropy::new(seed + 1)) as BoxedEntropy).unwrap();
    // Each side pumps only its own end of the link, so the phone's end
    // does its handshake on a thread of its own.
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let established = phone.establish(Duration::from_secs(10)).is_ok();
        let _ = tx.send((phone, established));
    });
    mac.establish(Duration::from_secs(10)).expect("the Mac's end of the handshake");
    let (phone, established) = rx.recv().expect("the phone's end");
    assert!(established, "the phone's end of the handshake");
    let runner = Runner::with_claims(mac, HandoffManager::new(MAC, PHONE, timeouts()), devices, claims.clone(), owner)
        .with_clock(clock.now())
        .phone_handoff(holdoffs.clone(), timeouts(), phone::Timings { hold_off_ms: 60_000, poll_ms: 20 });
    Rig { runner, phone, devices: fake }
}

impl Rig {
    fn device_id(&self) -> DeviceId {
        DeviceIds::new(&PairingKey(KEY)).id(X)
    }

    /// Steps until `done` holds or `limit` passes; returns what the
    /// runner reported.
    fn step_until(&mut self, what: &str, limit: Duration, mut done: impl FnMut(&Rig) -> bool) -> Vec<RunnerEvent> {
        let deadline = Instant::now() + limit;
        let mut events = Vec::new();
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            events.extend(self.runner.step(Duration::from_millis(5)));
        }
        events
    }

    /// Steps for `how_long`, answering the Mac's questions and pings;
    /// returns the rest of what the phone received.
    fn settle(&mut self, how_long: Duration) -> Vec<Message> {
        let deadline = Instant::now() + how_long;
        let mut read = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            self.runner.step(Duration::from_millis(5));
            while let Ok(Some(message)) = self.phone.recv(Duration::from_millis(1)) {
                match message {
                    Message::DeviceWhere { device } => {
                        let _ = self.phone.send(&Message::DeviceThere { device, paired: false, connected: false });
                    }
                    Message::Ping { token } => {
                        let _ = self.phone.send(&Message::Pong { token });
                    }
                    other => read.push(other),
                }
            }
            let _ = left;
        }
        read
    }

    /// What the phone received, until `count` messages or `limit`.
    fn read_phone_until(&mut self, count: usize, limit: Duration) -> Vec<Message> {
        let deadline = Instant::now() + limit;
        let mut read = Vec::new();
        while read.len() < count {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
            match self.phone.recv(left) {
                Ok(Some(message)) => read.push(message),
                Ok(None) => {}
                Err(e) => panic!("the phone's link: {e}"),
            }
        }
        read
    }

    /// What the phone received since the last read.
    fn read_phone(&mut self, how_long: Duration) -> Vec<Message> {
        let deadline = Instant::now() + how_long;
        let mut read = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.phone.recv(left) {
                Ok(Some(message)) => read.push(message),
                Ok(None) => break,
                Err(e) => panic!("the phone's link: {e}"),
            }
        }
        read
    }
}

/// A device control whose second disconnect blocks until the test opens
/// the gate: a call in flight for as long as the test needs.
struct Gated {
    inner: Arc<FakeDevices>,
    disconnects: Arc<AtomicU64>,
    gate: Mutex<Option<Receiver<()>>>,
}

impl DeviceControl for Gated {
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
        if self.disconnects.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
            if let Some(open) = self.gate.lock().unwrap().take() {
                let _ = open.recv_timeout(Duration::from_secs(20));
            }
        }
        self.inner.disconnect(address)
    }
}

fn gated() -> (Arc<Gated>, Arc<FakeDevices>, Sender<()>) {
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let (open, rx) = channel();
    (Arc::new(Gated { inner: fake.clone(), disconnects: Arc::new(AtomicU64::new(0)), gate: Mutex::new(Some(rx)) }), fake, open)
}

#[test]
fn a_rekeep_of_an_ended_hold_off_is_not_started_when_the_claim_frees() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let devices: Arc<dyn DeviceControl> = fake.clone();
    let mut mac = rig(1, 1, devices, fake.clone(), &claims, &holdoffs, &clock);
    let release = request(0xa1);
    mac.phone.send(&Message::ReleaseToMe { id: release, device: mac.device_id() }).unwrap();
    let _ = mac.step_until("released", Duration::from_secs(5), |r| !r.devices.is_connected(X));
    assert_eq!(mac.settle(Duration::from_millis(100)), vec![Message::DeviceEvent { id: release, device: mac.device_id(), event: DeviceEvent::Released, reason: None }]);
    assert!(holdoffs.is_held_off(X));

    // The headphones page back while another session of this node holds
    // the device: the re-keep can only wait for the claim.
    claims.try_claim(X, 2);
    mac.devices.connect(X).unwrap();
    let _ = mac.step_until("the re-keep waits", Duration::from_secs(5), |r| !r.runner.deferred.is_empty());
    assert_eq!(mac.runner.deferred.len(), 1);
    assert_eq!(disconnects_of(&fake), 1);

    // Meanwhile the phone takes the device back on a newer session: the
    // hold-off is ended in the registry, and this session gives it up.
    assert_eq!(holdoffs.take_any(X).map(|held| held.request), Some(release));
    let events = mac.step_until("superseded", Duration::from_secs(5), |r| r.runner.phone.as_ref().is_some_and(|p| !p.machine.is_held_off(X)));
    assert!(events.iter().any(|e| matches!(e, RunnerEvent::Phone(PhoneEvent::Finished { outcome: phone::Outcome::Interrupted, .. }))), "{events:?}");
    assert!(mac.runner.deferred.is_empty() || claims.is_claimed(X), "the deferred call keeps waiting for the claim");

    // The claim frees: the retry finds nothing that still stands.
    claims.release(X, 2);
    let _ = mac.step_until("the retry ran", Duration::from_secs(5), |r| r.runner.deferred.is_empty());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(disconnects_of(&fake), 1, "the re-keep of the ended hold-off was not started: {:?}", fake.calls());
    assert!(mac.devices.is_connected(X), "the device the phone took back is left alone");
    assert!(mac.runner.phone.as_ref().unwrap().machine.is_idle());
}

#[test]
fn a_deferred_call_whose_deadline_passed_is_not_started() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let (gated, fake, open) = gated();
    let devices: Arc<dyn DeviceControl> = gated.clone();
    let mut first = rig(11, 1, devices.clone(), fake.clone(), &claims, &holdoffs, &clock);
    let release = request(0xb1);
    first.phone.send(&Message::ReleaseToMe { id: release, device: first.device_id() }).unwrap();
    let _ = first.step_until("released", Duration::from_secs(5), |r| !r.devices.is_connected(X));
    assert_eq!(gated.disconnects.load(Ordering::SeqCst), 1, "the first disconnect went through");
    // The headphones page back: the re-keep blocks in the device call and
    // holds the claim.
    first.devices.connect(X).unwrap();
    let _ = first.step_until("the re-keep is in flight", Duration::from_secs(5), |_| gated.disconnects.load(Ordering::SeqCst) == 2);
    assert!(claims.is_claimed(X));

    // The phone gives up on a newer session: its reconnect waits for the claim.
    let mut second = rig(12, 2, devices, fake.clone(), &claims, &holdoffs, &clock);
    second.phone.send(&Message::ReleaseReport { id: release, device: second.device_id(), got: false }).unwrap();
    let _ = second.step_until("the reconnect waits for the claim", Duration::from_secs(5), |r| !r.runner.deferred.is_empty());
    assert!(!second.runner.phone.as_ref().unwrap().machine.abandoned(release), "its deadline is ahead");

    // Time passes beyond the reconnect's deadline; then the claim frees
    // (the blocked re-keep returns) before the retry runs.
    clock.advance(60_000);
    let _ = open.send(());
    let _ = first.step_until("the first session let the device go", Duration::from_secs(5), |_| !claims.is_claimed(X));
    let before = fake.calls();
    let events = second.step_until("the retry", Duration::from_secs(5), |r| r.runner.deferred.is_empty());
    assert!(
        events.iter().any(|e| matches!(e, RunnerEvent::Phone(PhoneEvent::Finished { outcome: phone::Outcome::Nowhere, .. }))),
        "the reconnect was given up, not started: {events:?}"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fake.calls(), before, "no call was started after the deadline");
    assert!(!fake.is_connected(X));
}

/// A device control whose first device-list read blocks until the test
/// opens the gate, counting its reads.
struct SlowList {
    inner: Arc<FakeDevices>,
    once: AtomicBool,
    gate: Mutex<Option<Receiver<()>>>,
    reads: Arc<AtomicU64>,
}

impl DeviceControl for SlowList {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.once.swap(false, Ordering::SeqCst) {
            if let Some(open) = self.gate.lock().unwrap().take() {
                let _ = open.recv_timeout(Duration::from_secs(20));
            }
        }
        self.inner.paired_devices()
    }
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        self.inner.device(address)
    }
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        self.inner.connect(address)
    }
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        self.inner.disconnect(address)
    }
}

#[test]
fn peer_messages_waiting_for_a_slow_read_are_capped() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let (open, rx) = channel();
    let slow = Arc::new(SlowList { inner: fake.clone(), once: AtomicBool::new(true), gate: Mutex::new(Some(rx)), reads: Arc::new(AtomicU64::new(0)) });
    let mut mac = rig(21, 1, slow, fake.clone(), &claims, &holdoffs, &clock);
    // More requests than fit in the queue, all before the read answers.
    for n in 1..=(MAX_WAITING as u8 + 8) {
        mac.phone.send(&Message::ReleaseToMe { id: request(n), device: mac.device_id() }).unwrap();
        mac.runner.step(Duration::from_millis(2));
    }
    let early = mac.read_phone(Duration::from_millis(200));
    let refused: Vec<u8> = early
        .iter()
        .map(|m| match m {
            Message::DeviceEvent { id, event: DeviceEvent::Failed, reason: Some(Reason::Busy), .. } => id.0[0],
            other => panic!("nothing else is said before the read answers: {other:?}"),
        })
        .collect();
    assert_eq!(refused, vec![MAX_WAITING as u8 + 1, MAX_WAITING as u8 + 2, MAX_WAITING as u8 + 3, MAX_WAITING as u8 + 4, MAX_WAITING as u8 + 5, MAX_WAITING as u8 + 6, MAX_WAITING as u8 + 7, MAX_WAITING as u8 + 8], "what did not fit was refused at once");
    assert_eq!(mac.runner.phone.as_ref().unwrap().waiting.len(), MAX_WAITING);
    // The read answers: the queue is served, and the device is released once.
    let _ = open.send(());
    let rest = mac.settle(Duration::from_millis(1_000));
    let released = rest.iter().filter(|m| matches!(m, Message::DeviceEvent { event: DeviceEvent::Released, .. })).count();
    let busy = rest.iter().filter(|m| matches!(m, Message::DeviceEvent { event: DeviceEvent::Failed, reason: Some(Reason::Busy), .. })).count();
    assert_eq!((released, busy), (1, MAX_WAITING - 1), "{rest:?}");
    assert_eq!(disconnects_of(&fake), 1);
}

#[test]
fn a_handoff_toward_a_version_2_peer_asks_by_id_before_the_address_leaves() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let mut mac = rig(31, 1, fake.clone(), fake.clone(), &claims, &holdoffs, &clock);
    let device = mac.device_id();
    // A peer without devices, a phone: it answers "not paired", and the
    // handoff is refused without any address-bearing message.
    mac.runner.start(request(0xc1), X, DeviceKind::Audio, Plan::Give).unwrap();
    let asked = mac.read_phone(Duration::from_millis(200));
    assert_eq!(asked, vec![Message::DeviceWhere { device }], "only the id crosses the link");
    mac.phone.send(&Message::DeviceThere { device, paired: false, connected: false }).unwrap();
    let events = mac.step_until("refused", Duration::from_secs(5), |r| r.runner.asks.is_empty());
    assert_eq!(events, vec![RunnerEvent::Finished(Finished { id: request(0xc1), address: X, role: Role::Releaser, outcome: Outcome::Refused(Reason::NotPaired) })]);
    assert!(mac.read_phone(Duration::from_millis(100)).is_empty(), "no GiveOffer, no address");
    // The pull needs the device connected there.
    mac.runner.start(request(0xc2), X, DeviceKind::Audio, Plan::Take).unwrap();
    assert_eq!(mac.read_phone(Duration::from_millis(200)), vec![Message::DeviceWhere { device }]);
    mac.phone.send(&Message::DeviceThere { device, paired: true, connected: false }).unwrap();
    let events = mac.step_until("refused", Duration::from_secs(5), |r| r.runner.asks.is_empty());
    assert!(matches!(events.as_slice(), [RunnerEvent::Finished(Finished { outcome: Outcome::Refused(Reason::NotHolder), .. })]), "{events:?}");
    assert!(mac.read_phone(Duration::from_millis(100)).is_empty(), "no TakeRequest, no address");
    // A peer that has the device gets the handoff as before.
    mac.runner.start(request(0xc3), X, DeviceKind::Audio, Plan::Give).unwrap();
    assert_eq!(mac.read_phone(Duration::from_millis(200)), vec![Message::DeviceWhere { device }]);
    mac.phone.send(&Message::DeviceThere { device, paired: true, connected: false }).unwrap();
    let events = mac.step_until("offered", Duration::from_secs(5), |r| r.runner.manager.active_id(X).is_some());
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(mac.read_phone(Duration::from_millis(200)), vec![Message::GiveOffer { id: request(0xc3), address: X, kind: DeviceKind::Audio }]);
    assert!(claims.is_claimed(X));
}

#[test]
fn a_handoff_whose_question_is_not_answered_is_refused_or_lost_with_the_link() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let mut mac = rig(41, 1, fake.clone(), fake.clone(), &claims, &holdoffs, &clock);
    let device = mac.device_id();
    // No answer: refused when the question times out.
    mac.runner.start(request(0xd1), X, DeviceKind::Audio, Plan::Give).unwrap();
    assert_eq!(mac.read_phone(Duration::from_millis(200)), vec![Message::DeviceWhere { device }]);
    clock.advance(ASK_TIMEOUT_MS + 1);
    let events = mac.runner.step(Duration::from_millis(5));
    assert_eq!(events, vec![RunnerEvent::Finished(Finished { id: request(0xd1), address: X, role: Role::Releaser, outcome: Outcome::Refused(Reason::Timeout) })]);
    assert!(mac.runner.asks.is_empty() && !claims.is_claimed(X));
    // The link drops first: nothing was changed.
    mac.runner.start(request(0xd2), X, DeviceKind::Audio, Plan::Take).unwrap();
    let _ = mac.read_phone(Duration::from_millis(200));
    mac.phone.close();
    let events = mac.step_until("link lost", Duration::from_secs(5), |r| r.runner.link_lost());
    assert!(events.iter().any(|e| matches!(e, RunnerEvent::Finished(Finished { outcome: Outcome::LinkLost, .. }))), "{events:?}");
    assert!(mac.runner.asks.is_empty() && mac.runner.is_quiet());
}

fn slow_list() -> (Arc<SlowList>, Arc<FakeDevices>, Sender<()>, Arc<AtomicU64>) {
    slow_list_over(Arc::new(FakeDevices::new([headphones(true)])))
}

/// A slow first list read over `fake`, which other rigs may share.
fn slow_list_over(fake: Arc<FakeDevices>) -> (Arc<SlowList>, Arc<FakeDevices>, Sender<()>, Arc<AtomicU64>) {
    let (open, rx) = channel();
    let reads = Arc::new(AtomicU64::new(0));
    let slow = Arc::new(SlowList { inner: fake.clone(), once: AtomicBool::new(true), gate: Mutex::new(Some(rx)), reads: Arc::clone(&reads) });
    (slow, fake, open, reads)
}

fn where_answer(device: DeviceId, paired: bool, connected: bool) -> Message {
    Message::DeviceThere { device, paired, connected }
}

fn unknown_id(n: u8) -> DeviceId {
    DeviceId([n; 16])
}

#[test]
fn location_questions_are_deduplicated_and_then_answered_without_a_read() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let (slow, fake, open, reads) = slow_list();
    let mut mac = rig(61, 1, slow, fake.clone(), &claims, &holdoffs, &clock);
    let known = mac.device_id();
    // The first question starts the session's first list read, which is
    // slow. What waits is deduplicated, and capped.
    mac.phone.send(&Message::DeviceWhere { device: known }).unwrap();
    for _ in 0..20 {
        mac.phone.send(&Message::DeviceWhere { device: known }).unwrap();
    }
    for n in 1..=(MAX_WAITING as u8 + 8) {
        mac.phone.send(&Message::DeviceWhere { device: unknown_id(n) }).unwrap();
    }
    // The in-memory link delivers one message per step: step past them all.
    for _ in 0..(21 + MAX_WAITING + 8 + 5) {
        mac.runner.step(Duration::from_millis(2));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let early = mac.read_phone(Duration::from_millis(200));
    assert!(early.is_empty(), "nothing is answered before the read: {early:?}");
    assert_eq!(mac.runner.phone.as_ref().unwrap().waiting.len(), MAX_WAITING, "one entry per device: the repeated question is not queued twice: {:?}", mac.runner.phone.as_ref().unwrap().waiting);
    let _ = open.send(());
    let answered = mac.settle(Duration::from_millis(500));
    // The known device (paired, connected) and the unknown ones that fit.
    assert!(answered.contains(&where_answer(known, true, true)), "{answered:?}");
    let unknown: Vec<&Message> = answered.iter().filter(|m| matches!(m, Message::DeviceThere { device, paired: false, connected: false } if *device != known)).collect();
    assert_eq!(unknown.len(), MAX_WAITING - 1, "{answered:?}");
    assert_eq!(answered.len(), MAX_WAITING, "the rest was dropped, to be asked again: {answered:?}");
    // Once the list is known, any number of questions about a device of
    // this computer is answered at once, with the device's current state
    // and no further list read. (An id this computer cannot name still
    // needs a read to say so; the phone has none to ask about.)
    fake.disconnect(X).unwrap();
    for _ in 0..200 {
        mac.phone.send(&Message::DeviceWhere { device: known }).unwrap();
    }
    for _ in 0..205 {
        mac.runner.step(Duration::from_millis(2));
    }
    let answered = mac.read_phone_until(200, Duration::from_secs(5));
    assert!(answered.iter().all(|m| *m == where_answer(known, true, false)), "{answered:?}");
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the state comes from reading the device, not the list");
}

#[test]
fn a_report_is_served_while_a_list_read_is_slow() {
    // Session 1 holds the device off; session 2 gets the phone's give-up
    // while its own device-list read is blocked: the report is matched
    // by peer and request id, so it is served at once.
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let mut first = rig(71, 1, fake.clone(), fake.clone(), &claims, &holdoffs, &clock);
    let release = request(0xe1);
    first.phone.send(&Message::ReleaseToMe { id: release, device: first.device_id() }).unwrap();
    let _ = first.step_until("released", Duration::from_secs(5), |r| !r.devices.is_connected(X));
    let _ = first.settle(Duration::from_millis(50));
    assert!(holdoffs.is_held_off(X));

    let (slow, fake2, open, reads) = slow_list_over(fake.clone());
    let mut second = rig(72, 2, slow, fake2.clone(), &claims, &holdoffs, &clock);
    // Session 2's first list read is slow and still pending.
    second.phone.send(&Message::DeviceList).unwrap();
    let _ = second.step_until("the read is pending", Duration::from_secs(5), |_| reads.load(Ordering::SeqCst) == 1);
    second.phone.send(&Message::ReleaseReport { id: release, device: second.device_id(), got: false }).unwrap();
    let _ = second.step_until("the rollback runs", Duration::from_secs(5), |_| fake2.is_connected(X));
    assert!(!holdoffs.is_held_off(X));
    // The connect's result reaches the phone on a later step; the blocked
    // list read is still pending meanwhile.
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let told = second.settle(Duration::from_millis(300));
    assert_eq!(told, vec![Message::DeviceEvent { id: release, device: second.device_id(), event: DeviceEvent::BackOnMac, reason: None }]);
    // The blocked read answers when it can.
    let _ = open.send(());
    let _ = second.settle(Duration::from_millis(300));
}

#[test]
fn a_forgotten_peer_cannot_register_a_hold_off() {
    let (claims, holdoffs) = shared_tables();
    let clock = Clock::default();
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let mut mac = rig(81, 1, fake.clone(), fake.clone(), &claims, &holdoffs, &clock);
    holdoffs.forget_peer(PHONE);
    let release = request(0xf1);
    mac.phone.send(&Message::ReleaseToMe { id: release, device: mac.device_id() }).unwrap();
    let mut events = Vec::new();
    while mac.runner.phone.as_ref().is_some_and(|p| p.machine.is_idle()) {
        events.extend(mac.runner.step(Duration::from_millis(5)));
    }
    events.extend(mac.step_until("released", Duration::from_secs(5), |r| r.runner.phone.as_ref().is_some_and(|p| p.machine.is_idle())));
    // The disconnect ran (the request had been accepted), but the device
    // is not kept away for a peer that was forgotten.
    assert!(events.iter().any(|e| matches!(e, RunnerEvent::Phone(PhoneEvent::Finished { outcome: phone::Outcome::Interrupted, .. }))), "{events:?}");
    assert!(!holdoffs.is_held_off(X));
    mac.devices.connect(X).unwrap();
    let _ = mac.settle(Duration::from_millis(300));
    assert!(mac.devices.is_connected(X));
    assert_eq!(disconnects_of(&fake), 1);
}
