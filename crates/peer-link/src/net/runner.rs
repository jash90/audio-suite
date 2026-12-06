//! Drives a [`HandoffManager`] over an established [`Link`]: device calls
//! run on worker threads (IOBluetooth blocks for seconds), deadlines fire
//! from a monotonic clock, `Ping` is answered, and the peer is asked where
//! this computer's devices are. Over a link of protocol version 2 or
//! later devices are named by opaque id: the location exchange goes by
//! id, a Mac-to-Mac handoff asks by id before any address leaves, and the
//! phone handoff is served ([`PhoneHandoff`]): the device list, release to
//! the peer and take-back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::claims::{DeviceClaims, HeldOff, HoldOffs};
use super::link::Link;
use crate::device::{DeviceEntry, DeviceId, DeviceIds};
use crate::handoff::phone::{self, PhoneHandoff};
use crate::handoff::{Action, DeviceOp, HandoffManager, Outcome, Role, Timeouts};
use crate::message::{DeviceEvent, MAX_LISTED_DEVICES, PHONE_HANDOFF_VERSION};
use crate::{DeviceAddress, DeviceControl, DeviceError, DeviceInfo, DeviceKind, HandoffId, Message, PeerId, Reason};

/// Which way a locally started handoff goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Pull the device here (this computer takes over).
    Take,
    /// Push it to the peer (this computer releases).
    Give,
}

/// A finished handoff as reported to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub id: HandoffId,
    pub address: DeviceAddress,
    pub role: Role,
    pub outcome: Outcome,
}

/// A request of the phone handoff that started or ended here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneEvent {
    /// A request was accepted. `device_name` is what the device is called
    /// on this computer, as read for the request (it may be empty).
    Started { id: HandoffId, address: DeviceAddress, request: phone::Request, device_name: String },
    Finished { id: HandoffId, address: DeviceAddress, request: phone::Request, outcome: phone::Outcome },
}

/// What happened during a [`Runner::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    /// The peer started a handoff and this side went along.
    Started { id: HandoffId, address: DeviceAddress, role: Role },
    Finished(Finished),
    /// The peer's answer to a device query (`DeviceState` or `DeviceThere`).
    DeviceState { address: DeviceAddress, paired: bool, connected: bool },
    Phone(PhoneEvent),
}

/// The runner's monotonic clock in milliseconds. Tests inject one.
pub type Now = Arc<dyn Fn() -> u64 + Send + Sync>;

/// How long a peer of version 2 gets to answer, by device id, whether it
/// has a device before a Mac-to-Mac handoff toward it is refused.
pub const ASK_TIMEOUT_MS: u64 = 5_000;

/// Messages of the peer that may wait for one device-list read. A peer
/// that sends more gets `Failed(busy)` at once (a question is dropped and
/// asked again): the queue must not grow with what a peer sends while a
/// read is slow. Location questions are deduplicated, and once the
/// session has read its list they are answered without a read at all, so
/// a refresh that asks about every paired device does not fill the queue.
const MAX_WAITING: usize = MAX_LISTED_DEVICES;

/// A Mac-to-Mac handoff that waits for the peer's answer by id
/// (`docs/phone-handoff.md`, section 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingStart {
    id: HandoffId,
    address: DeviceAddress,
    kind: DeviceKind,
    plan: Plan,
    deadline: u64,
}

/// What a worker thread reports back.
enum DeviceResult {
    Op(HandoffId, DeviceAddress, DeviceOp, Result<(), DeviceError>),
    /// The paired devices, read for the phone handoff.
    List(Result<Vec<DeviceInfo>, DeviceError>),
}

/// A message of the peer that waits for the device list to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    List,
    Release { id: HandoffId, device: DeviceId },
    Connect { id: HandoffId, device: DeviceId },
    /// "Is this device paired with you, and connected there?"
    Where { device: DeviceId },
}

/// The phone handoff of this session (`None` over a version 1 link).
struct Phone {
    machine: PhoneHandoff,
    peer: PeerId,
    /// The devices this session keeps away, and the request that asked
    /// for it, as registered in the node's [`HoldOffs`].
    held: BTreeMap<DeviceAddress, HandoffId>,
    waiting: Vec<Waiting>,
    /// A worker is reading the device list.
    reading: bool,
    /// The devices of the last list read, by the id the peer knows them
    /// by. An id does not change, so a location question is answered from
    /// this, with a fresh read of the device's state, without another
    /// list read.
    known: BTreeMap<DeviceId, DeviceAddress>,
}

/// A device call that waits for the device claim.
type Deferred = (HandoffId, DeviceAddress, DeviceOp);

pub struct Runner {
    pub link: Link,
    pub manager: HandoffManager,
    devices: Arc<dyn DeviceControl>,
    results_tx: Sender<DeviceResult>,
    results_rx: Receiver<DeviceResult>,
    in_flight: BTreeMap<DeviceAddress, usize>,
    claims: DeviceClaims,
    holdoffs: HoldOffs,
    owner: u64,
    claimed: BTreeSet<DeviceAddress>,
    /// Phone handoff calls that could not start: another session holds the device.
    deferred: Vec<Deferred>,
    /// Names devices by opaque id for a peer of version 2 (`None` over a
    /// version 1 link, which has no ids).
    ids: Option<DeviceIds>,
    /// The devices of the `DeviceWhere` questions this session sent, to
    /// read the answers.
    asked: BTreeMap<DeviceId, DeviceAddress>,
    /// Mac-to-Mac handoffs that wait for such an answer.
    asks: BTreeMap<DeviceId, PendingStart>,
    phone: Option<Phone>,
    events: Vec<RunnerEvent>,
    now: Now,
    link_lost: bool,
    received: u64,
}

impl Runner {
    /// A runner with claims of its own (one session per process).
    pub fn new(link: Link, manager: HandoffManager, devices: Arc<dyn DeviceControl>) -> Self {
        Self::with_claims(link, manager, devices, DeviceClaims::new(), 0)
    }

    /// A runner that shares device claims with the other sessions of a
    /// node; `owner` tells this session apart.
    pub fn with_claims(link: Link, manager: HandoffManager, devices: Arc<dyn DeviceControl>, claims: DeviceClaims, owner: u64) -> Self {
        let (results_tx, results_rx) = channel();
        let ids = if link.version() >= PHONE_HANDOFF_VERSION { link.peer().map(|p| DeviceIds::new(&p.key)) } else { None };
        let started = Instant::now();
        Runner {
            link,
            manager,
            devices,
            results_tx,
            results_rx,
            in_flight: BTreeMap::new(),
            claims,
            holdoffs: HoldOffs::new(),
            owner,
            claimed: BTreeSet::new(),
            deferred: Vec::new(),
            ids,
            asked: BTreeMap::new(),
            asks: BTreeMap::new(),
            phone: None,
            events: Vec::new(),
            now: Arc::new(move || started.elapsed().as_millis() as u64),
            link_lost: false,
            received: 0,
        }
    }

    /// Uses `now` as the monotonic clock (milliseconds); tests inject one
    /// they set.
    pub fn with_clock(mut self, now: Now) -> Self {
        self.now = now;
        self
    }

    /// Shares the hold-offs of the node with this runner, and serves the
    /// phone handoff over its link (`docs/phone-handoff.md`, section 6.2).
    /// The phone handoff needs a version 2 link and the handshake done:
    /// an older peer never sees the version 2 messages. The shared
    /// hold-offs matter for every link: a Mac-to-Mac handoff that takes a
    /// device ends a hold-off of any session, whatever protocol version
    /// it speaks.
    pub fn phone_handoff(mut self, holdoffs: HoldOffs, timeouts: Timeouts, timings: phone::Timings) -> Self {
        self.holdoffs = holdoffs;
        if let Some(ids) = self.ids.clone() {
            if let Some(peer) = self.link.peer() {
                self.phone = Some(Phone {
                    machine: PhoneHandoff::new(ids, timeouts, timings),
                    peer: peer.id,
                    held: BTreeMap::new(),
                    waiting: Vec::new(),
                    reading: false,
                    known: BTreeMap::new(),
                });
            }
        }
        self
    }

    pub fn now_ms(&self) -> u64 {
        (self.now)()
    }

    /// Nothing running, nothing to wait for. A hold-off keeps the runner
    /// busy after the link is gone, so that it still runs its window.
    pub fn is_quiet(&self) -> bool {
        self.manager.is_idle() && self.in_flight.is_empty() && self.deferred.is_empty() && self.asks.is_empty() && self.phone.as_ref().is_none_or(|p| p.machine.is_idle() && !p.reading && p.waiting.is_empty())
    }

    pub fn link_lost(&self) -> bool {
        self.link_lost
    }

    /// Messages received so far (liveness for the caller).
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Sends unless the link is gone (a lost link is reported by `step`).
    pub fn send(&mut self, message: &Message) {
        if !self.link_lost {
            log_message("send", message);
            if let Err(error) = self.link.send(message) {
                log::warn!("send failed: {error}");
            }
        }
    }

    /// Asks the peer where these devices are: by opaque id over a version
    /// 2 session, so that no address crosses it; by address over version
    /// 1, which has no ids.
    pub fn query_devices(&mut self, addresses: &[DeviceAddress]) {
        if self.link_lost {
            return;
        }
        for &address in addresses {
            match self.ids.as_ref() {
                Some(ids) => {
                    let device = ids.id(address);
                    self.asked.insert(device, address);
                    self.send(&Message::DeviceWhere { device });
                }
                None => self.send(&Message::DeviceQuery { address }),
            }
        }
    }

    /// Starts a handoff of `address` with the peer. Over a version 2
    /// session this only asks the peer, by id, whether it has the device:
    /// the handoff starts when the answer says so, and is reported as
    /// refused otherwise (`docs/phone-handoff.md`, section 5.3).
    pub fn start(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, plan: Plan) -> Result<(), Reason> {
        log::info!("{id:?}: start {plan:?} of {address} ({kind:?})");
        let started = self.start_inner(id, address, kind, plan);
        if let Err(reason) = started {
            log::warn!("{id:?}: {plan:?} of {address} not started: {reason}");
        }
        started
    }

    fn start_inner(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, plan: Plan) -> Result<(), Reason> {
        if self.link_lost {
            return Err(Reason::Cancelled);
        }
        if self.phone.as_ref().is_some_and(|p| p.machine.is_busy(address)) {
            return Err(Reason::Busy);
        }
        // Over a version 2 session the address follows only a peer that
        // has the device: ask by opaque id first. A peer without devices,
        // a phone, answers "not paired" and never sees the address.
        if let Some(ids) = self.ids.as_ref() {
            let device = ids.id(address);
            if self.asks.contains_key(&device) {
                return Err(Reason::Busy);
            }
            let deadline = self.now_ms() + ASK_TIMEOUT_MS;
            self.asks.insert(device, PendingStart { id, address, kind, plan, deadline });
            self.send(&Message::DeviceWhere { device });
            return Ok(());
        }
        self.start_now(id, address, kind, plan)
    }

    /// Starts a Mac-to-Mac handoff at once: over a version 1 session, or
    /// over a version 2 one once the peer said it has the device.
    fn start_now(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, plan: Plan) -> Result<(), Reason> {
        // Every pull comes through here (the window, the CLI, a move queued
        // while the peer was away, a version 2 answer): with Bluetooth off
        // the peer is not asked to release what this Mac cannot connect.
        if plan == Plan::Take && !self.devices.powered() {
            return Err(Reason::DeviceError);
        }
        if !self.claims.try_claim(address, self.owner) {
            log::warn!("{id:?}: {address} is claimed by another session or a call still running");
            return Err(Reason::Busy);
        }
        self.claimed.insert(address);
        // A Mac-to-Mac handoff takes the device: any hold-off ends.
        self.end_hold_off(address);
        let now = self.now_ms();
        let started = match plan {
            Plan::Take => self.manager.take(id, address, kind, now),
            Plan::Give => self.manager.give(id, address, kind, now),
        };
        match started {
            Ok(actions) => {
                self.apply(actions);
                Ok(())
            }
            Err(reason) => {
                self.release_idle_claims();
                Err(reason)
            }
        }
    }

    fn apply(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Send(message) => self.send(&message),
                Action::Device { id, address, op } => self.spawn_op(id, address, op),
                Action::Finished { id, address, role, outcome } => self.events.push(RunnerEvent::Finished(Finished { id, address, role, outcome })),
            }
        }
    }

    /// Runs a device call on a worker thread and reports it back. Callers
    /// hold the device claim for it.
    fn spawn_op(&mut self, id: HandoffId, address: DeviceAddress, op: DeviceOp) {
        *self.in_flight.entry(address).or_default() += 1;
        let devices = Arc::clone(&self.devices);
        let tx = self.results_tx.clone();
        log::info!("{id:?}: {op:?} {address} begins");
        std::thread::spawn(move || {
            let begun = Instant::now();
            let result = match op {
                DeviceOp::Connect => devices.connect(address),
                DeviceOp::Disconnect => devices.disconnect(address),
            };
            log::info!("{id:?}: {op:?} {address} returned {result:?} after {} ms", begun.elapsed().as_millis());
            let _ = tx.send(DeviceResult::Op(id, address, op, result));
        });
    }

    fn apply_phone(&mut self, actions: Vec<phone::Action>) {
        for action in actions {
            match action {
                phone::Action::Send(message) => self.send(&message),
                phone::Action::Device { id, address, op } => self.start_phone_call(id, address, op),
                phone::Action::Finished { id, address, request, outcome } => {
                    self.events.push(RunnerEvent::Phone(PhoneEvent::Finished { id, address, request, outcome }));
                }
            }
        }
    }

    /// A device call of the phone handoff runs under the device claim, as
    /// any other. While another session holds the claim the call waits;
    /// it starts when the claim is free, unless the machine forgot it.
    fn start_phone_call(&mut self, id: HandoffId, address: DeviceAddress, op: DeviceOp) {
        if self.claims.try_claim(address, self.owner) {
            self.claimed.insert(address);
            self.spawn_op(id, address, op);
        } else {
            self.deferred.push((id, address, op));
        }
    }

    fn run_deferred(&mut self) {
        let waiting = std::mem::take(&mut self.deferred);
        for (id, address, op) in waiting {
            // The call must still be wanted: the request must stand, and
            // it must be the very call that was deferred. A re-keep whose
            // hold-off was ended meanwhile (another request or session
            // took the device) is not started after all.
            let pending = self.phone.as_ref().and_then(|p| p.machine.pending(id));
            match pending {
                // A connect never depends on a hold-off, so the machine
                // forgot this request: nothing to tell.
                None if op == DeviceOp::Connect => continue,
                // A re-keep whose hold-off was ended: the machine still
                // knows the request, and hears that nothing was done.
                None => {
                    let now = self.now_ms();
                    let actions = self.phone.as_mut().map(|p| p.machine.on_device_result(id, address, op, Err(DeviceError::NotConnected), now)).unwrap_or_default();
                    self.apply_phone(actions);
                    continue;
                }
                Some(pending) if pending.address != address || pending.op != op => continue,
                Some(pending) => {
                    let now = self.now_ms();
                    if now >= pending.deadline || pending.abandoned {
                        // Its deadline passed while it waited. The machine
                        // gives it up as it would on its next tick, then
                        // hears that nothing was done.
                        let mut actions = self.phone.as_mut().map(|p| p.machine.tick(now)).unwrap_or_default();
                        actions.extend(self.phone.as_mut().map(|p| p.machine.on_device_result(id, address, op, Err(DeviceError::Unsupported), now)).unwrap_or_default());
                        self.apply_phone(actions);
                    } else {
                        self.start_phone_call(id, address, op);
                    }
                }
            }
        }
    }

    /// Runs `f` with this session's phone handoff, if it has one.
    fn with_phone(&mut self, f: impl FnOnce(&mut Self, &mut Phone)) {
        if let Some(mut phone) = self.phone.take() {
            f(self, &mut phone);
            self.phone = Some(phone);
        }
    }

    /// A message of the peer that needs the device list: answer it when
    /// the list is read (one read at a time).
    fn phone_ask(&mut self, waiting: Waiting) {
        self.with_phone(|runner, phone| runner.ask(phone, waiting));
    }

    fn ask(&mut self, phone: &mut Phone, waiting: Waiting) {
        // A read can be slow (IOBluetooth); a peer that keeps sending
        // meanwhile must not make the queue grow. What does not fit is
        // refused at once; nothing was started for it, so it leaves no
        // record.
        // A location question that already waits is answered with it.
        if matches!(waiting, Waiting::Where { device } if phone.waiting.iter().any(|w| matches!(w, Waiting::Where { device: d } if *d == device))) {
            return;
        }
        if phone.waiting.len() >= MAX_WAITING {
            let request = match waiting {
                Waiting::Release { id, device } => Some((id, device, phone::Request::Release)),
                Waiting::Connect { id, device } => Some((id, device, phone::Request::Connect)),
                _ => None,
            };
            if let Some((id, device, _)) = request {
                self.send(&Message::DeviceEvent { id, device, event: DeviceEvent::Failed, reason: Some(Reason::Busy) });
            }
            return;
        }
        phone.waiting.push(waiting);
        if phone.reading {
            return;
        }
        phone.reading = true;
        let devices = Arc::clone(&self.devices);
        let tx = self.results_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(DeviceResult::List(devices.paired_devices()));
        });
    }

    /// The device list is read: answer what waited for it.
    fn phone_listed(&mut self, result: Result<Vec<DeviceInfo>, DeviceError>) {
        let mut replies = Vec::new();
        let mut started = Vec::new();
        self.with_phone(|runner, phone| {
            phone.reading = false;
            let waiting = std::mem::take(&mut phone.waiting);
            let ids = runner.ids.clone().expect("a session with the phone handoff names devices by id");
            let refuse = |id: HandoffId, device: DeviceId, reason: Reason| Message::DeviceEvent {
                id,
                device,
                event: DeviceEvent::Failed,
                reason: Some(reason),
            };
            match result {
                Ok(list) => {
                    phone.known = list.iter().map(|d| (ids.id(d.address), d.address)).collect();
                    for w in waiting {
                        match w {
                            Waiting::List => {
                                let devices = DeviceEntry::list(&ids, &list);
                                replies.push(Message::Devices { problem: None, devices });
                            }
                            // A device the system does not know is "not
                            // paired"; a known one gets its current state.
                            Waiting::Where { device } => {
                                let address = ids.resolve(&list, device).map(|info| info.address);
                                replies.push(match address.map(|address| runner.devices.device(address)) {
                                    Some(Ok(info)) => Message::DeviceThere { device, paired: info.paired, connected: info.connected },
                                    _ => Message::DeviceThere { device, paired: false, connected: false },
                                });
                            }
                            Waiting::Release { id, device } => match ids.resolve(&list, device) {
                                None => replies.push(refuse(id, device, Reason::UnknownDevice)),
                                Some(info) => {
                                    let name = info.name.clone();
                                    if runner.phone_request(phone, id, info.address, device, phone::Request::Release) {
                                        started.push((id, info.address, phone::Request::Release, name));
                                    }
                                }
                            },
                            Waiting::Connect { id, device } => match ids.resolve(&list, device) {
                                None => replies.push(refuse(id, device, Reason::UnknownDevice)),
                                Some(info) => {
                                    let name = info.name.clone();
                                    if runner.phone_request(phone, id, info.address, device, phone::Request::Connect) {
                                        started.push((id, info.address, phone::Request::Connect, name));
                                    }
                                }
                            },
                        }
                    }
                }
                // Without the list nothing can be resolved. Every request
                // is refused; a list or location request gets no answer
                // (the peer asks again).
                Err(_) => {
                    for w in waiting {
                        if let Waiting::Release { id, device } | Waiting::Connect { id, device } = w {
                            replies.push(refuse(id, device, Reason::DeviceError));
                        }
                    }
                }
            }
        });
        for message in replies {
            self.send(&message);
        }
        self.events.extend(started.into_iter().map(|(id, address, request, device_name)| RunnerEvent::Phone(PhoneEvent::Started { id, address, request, device_name })));
    }

    /// Starts a release or a take-back of `address` for the peer. False
    /// (and a reply queued) when another handoff has the device.
    fn phone_request(&mut self, phone: &mut Phone, id: HandoffId, address: DeviceAddress, device: DeviceId, request: phone::Request) -> bool {
        // A release is already running while the device is held off, on
        // this session or on another one.
        let refused = request == phone::Request::Release && (phone.machine.is_held_off(address) || self.holdoffs.is_held_off(address));
        if refused || !self.claims.try_claim(address, self.owner) {
            self.send(&Message::DeviceEvent { id, device, event: DeviceEvent::Failed, reason: Some(Reason::Busy) });
            self.events.push(RunnerEvent::Phone(PhoneEvent::Finished { id, address, request, outcome: phone::Outcome::Failed(Reason::Busy) }));
            return false;
        }
        // A take-back ends any hold-off: another session's here in the
        // registry, this session's own in the machine.
        if request == phone::Request::Connect && !phone.machine.is_held_off(address) {
            self.holdoffs.take_any(address);
        }
        self.claimed.insert(address);
        let now = self.now_ms();
        let actions = match request {
            phone::Request::Release => phone.machine.release(id, address, now),
            phone::Request::Connect => phone.machine.connect(id, address, now),
        };
        self.apply_phone(actions);
        true
    }

    /// `ReleaseReport`: the peer has the device, or gave it up. Served
    /// on whichever session it arrives: this session's request, or the
    /// hold-off of this peer that another session keeps. Neither needs a
    /// device-list read, so a report is never lost to a slow one.
    fn phone_report(&mut self, id: HandoffId, device: DeviceId, got: bool) {
        self.with_phone(|runner, phone| {
            let own = phone.machine.address_of(id);
            let other = runner.holdoffs.request_of(phone.peer, id);
            for address in own.into_iter().chain(other) {
                if runner.ids.as_ref().is_some_and(|ids| ids.id(address) == device) {
                    if own == Some(address) {
                        let actions = phone.machine.report(id, got, runner.now_ms());
                        runner.apply_phone(actions);
                    } else {
                        runner.phone_foreign_report(phone, id, address, got);
                    }
                    return;
                }
            }
        });
    }

    /// Answers `DeviceWhere` for a device this session can name: its state
    /// is read now (as the version 1 `DeviceQuery` reads it), without a
    /// list read.
    fn answer_where(&mut self, device: DeviceId, address: Option<DeviceAddress>) {
        let reply = match address.map(|address| self.devices.device(address)) {
            Some(Ok(info)) => Message::DeviceThere { device, paired: info.paired, connected: info.connected },
            _ => Message::DeviceThere { device, paired: false, connected: false },
        };
        self.send(&reply);
    }

    /// A report for a request this session does not know. It counts only
    /// for a hold-off of this peer, with that request id, that another
    /// session of this computer still keeps; then it has the effect it
    /// would have had there (`docs/phone-handoff.md`, section 6.2).
    fn phone_foreign_report(&mut self, phone: &mut Phone, id: HandoffId, address: DeviceAddress, got: bool) {
        match self.holdoffs.get(address) {
            Some(held) if held.peer == phone.peer && held.request == id => {}
            _ => return,
        }
        // The hold-off ends here, whatever the report says.
        self.holdoffs.take_any(address);
        if got {
            self.events.push(RunnerEvent::Phone(PhoneEvent::Finished { id, address, request: phone::Request::Release, outcome: phone::Outcome::MovedToPeer }));
            return;
        }
        // The peer gave up: reconnect the device from this session, and
        // tell the peer here (the old link is gone).
        let actions = phone.machine.resume_rollback(id, address, self.now_ms());
        self.apply_phone(actions);
    }

    /// Another handoff takes `address` (Mac to Mac): its hold-off ends,
    /// here and in the registry.
    fn end_hold_off(&mut self, address: DeviceAddress) {
        self.holdoffs.take_any(address);
        self.with_phone(|runner, phone| {
            let actions = phone.machine.cancel(address);
            runner.apply_phone(actions);
        });
    }

    /// Phone handoffs: keep the registry in step with the machine, read
    /// the connection state of held-off devices, fire deadlines. Runs
    /// after the link is gone too, so a hold-off finishes its window.
    fn phone_step(&mut self) {
        self.with_phone(|runner, phone| {
            let now = runner.now_ms();
            let mut actions = phone.sync_hold_offs(&runner.holdoffs, runner.owner);
            for address in phone.machine.polls_due(now).collect::<Vec<_>>() {
                let connected = runner.devices.device(address).map(|d| d.connected).unwrap_or(false);
                actions.extend(phone.machine.observed(address, connected, now));
            }
            actions.extend(phone.machine.tick(now));
            runner.apply_phone(actions);
        });
    }

    /// A device is claimed while a handoff runs on it. A hold-off alone
    /// does not claim: the hold-off registry keeps other handoffs off the
    /// device, and another session must be able to take a device back
    /// while the session that released it is still holding it off.
    fn release_idle_claims(&mut self) {
        let phone_keeps = |a: &DeviceAddress| self.phone.as_ref().is_some_and(|p| p.machine.is_busy(*a));
        let idle: Vec<DeviceAddress> =
            self.claimed.iter().copied().filter(|a| !self.manager.is_busy(*a) && !self.in_flight.contains_key(a) && !phone_keeps(a)).collect();
        for address in idle {
            self.claimed.remove(&address);
            self.claims.release(address, self.owner);
        }
    }

    fn on_message(&mut self, message: Message) {
        log_message("recv", &message);
        self.received += 1;
        let now = self.now_ms();
        match message {
            // The version 1 exchange of device locations.
            Message::DeviceQuery { address } => {
                let reply = match self.devices.device(address) {
                    Ok(info) => Message::DeviceState { address, paired: info.paired, connected: info.connected },
                    Err(_) => Message::DeviceState { address, paired: false, connected: false },
                };
                self.send(&reply);
            }
            Message::DeviceState { address, paired, connected } => self.events.push(RunnerEvent::DeviceState { address, paired, connected }),
            // The version 2 exchange, by opaque id.
            Message::DeviceWhere { device } => {
                // Known from a list read of this session: answered at
                // once. Otherwise the first read of the session names it.
                let known = self.phone.as_ref().and_then(|p| p.known.get(&device).copied());
                match known {
                    Some(address) => self.answer_where(device, Some(address)),
                    None => self.phone_ask(Waiting::Where { device }),
                }
            }
            Message::DeviceThere { device, paired, connected } => {
                if let Some(address) = self.asked.remove(&device) {
                    self.events.push(RunnerEvent::DeviceState { address, paired, connected });
                }
                // A Mac-to-Mac handoff that waited for this answer: the
                // device moves only if the peer has it.
                if let Some(pending) = self.asks.remove(&device) {
                    let there = match pending.plan {
                        Plan::Give => paired,
                        Plan::Take => connected,
                    };
                    let refused = match pending.plan {
                        Plan::Give => Reason::NotPaired,
                        Plan::Take => Reason::NotHolder,
                    };
                    let started = if there { self.start_now(pending.id, pending.address, pending.kind, pending.plan) } else { Err(refused) };
                    if let Err(reason) = started {
                        let role = if pending.plan == Plan::Take { Role::Taker } else { Role::Releaser };
                        self.events.push(RunnerEvent::Finished(Finished { id: pending.id, address: pending.address, role, outcome: Outcome::Refused(reason) }));
                    }
                }
            }
            Message::Ping { token } => self.send(&Message::Pong { token }),
            Message::Bye => self.lose_link(),
            Message::DeviceList => self.phone_ask(Waiting::List),
            Message::ReleaseToMe { id, device } => self.phone_ask(Waiting::Release { id, device }),
            Message::ConnectThere { id, device } => self.phone_ask(Waiting::Connect { id, device }),
            Message::ReleaseReport { id, device, got } => self.phone_report(id, device, got),
            Message::TakeRequest { id, address, .. } | Message::GiveOffer { id, address, .. } => {
                // An offer this Mac could only take by connecting: with
                // Bluetooth off it is refused before the peer releases.
                if matches!(message, Message::GiveOffer { .. }) && !self.devices.powered() {
                    self.send(&Message::Refused { id, reason: Reason::DeviceError });
                    return;
                }
                // Another session of this node, or a phone request, works on the device.
                if !self.claims.try_claim(address, self.owner) || self.phone.as_ref().is_some_and(|p| p.machine.is_busy(address)) {
                    log::warn!("{id:?}: the peer's request for {address} is refused: claimed by another session, a call still running or a phone request");
                    self.send(&Message::Refused { id, reason: Reason::Busy });
                    return;
                }
                self.claimed.insert(address);
                self.end_hold_off(address);
                let role = if matches!(message, Message::TakeRequest { .. }) { Role::Releaser } else { Role::Taker };
                let actions = self.manager.on_message(&message, now);
                self.apply(actions);
                if self.manager.active_id(address) == Some(id) {
                    self.events.push(RunnerEvent::Started { id, address, role });
                }
            }
            other => {
                let actions = self.manager.on_message(&other, now);
                self.apply(actions);
            }
        }
    }

    /// One turn: device results, messages (waiting up to `wait` for the
    /// first), deadlines. Returns what happened in this turn.
    pub fn step(&mut self, wait: Duration) -> Vec<RunnerEvent> {
        while let Ok(result) = self.results_rx.try_recv() {
            match result {
                DeviceResult::Op(id, address, op, result) => {
                    if let Some(n) = self.in_flight.get_mut(&address) {
                        *n -= 1;
                        if *n == 0 {
                            self.in_flight.remove(&address);
                        }
                    }
                    let now = self.now_ms();
                    let actions = self.manager.on_device_result(id, op, result.clone(), now);
                    self.apply(actions);
                    let mut told = Vec::new();
                    let mut synced = Vec::new();
                    self.with_phone(|runner, phone| {
                        told.extend(phone.machine.on_device_result(id, address, op, result, runner.now_ms()));
                        // A hold-off that starts now is registered before the
                        // peer hears of it, so another session can end it.
                        synced.extend(phone.sync_hold_offs(&runner.holdoffs, runner.owner));
                    });
                    // The device call is over: the claim is free before the
                    // peer hears its result (another session may act on it).
                    self.release_idle_claims();
                    self.apply_phone(told);
                    self.apply_phone(synced);
                }
                DeviceResult::List(result) => self.phone_listed(result),
            }
        }
        if self.link_lost {
            std::thread::sleep(wait.min(Duration::from_millis(20)));
        } else {
            match self.link.recv(wait) {
                Ok(Some(message)) => {
                    self.on_message(message);
                    while !self.link_lost {
                        let Some(message) = self.link.try_recv() else { break };
                        self.on_message(message);
                    }
                }
                Ok(None) => {}
                Err(_) => self.lose_link(),
            }
        }
        let now = self.now_ms();
        let actions = self.manager.tick(now);
        self.apply(actions);
        // The phone machine's deadlines fire before calls that waited
        // for the device claim are retried: one whose deadline passed is
        // given up, not started.
        self.phone_step();
        self.run_deferred();
        self.expire_asks(now);
        self.release_idle_claims();
        for event in &self.events {
            match event {
                RunnerEvent::Finished(Finished { outcome: Outcome::Moved, .. }) | RunnerEvent::Started { .. } => log::info!("{event:?}"),
                RunnerEvent::Finished(_) => log::warn!("{event:?}"),
                _ => log::debug!("{event:?}"),
            }
        }
        std::mem::take(&mut self.events)
    }

    /// A Mac-to-Mac handoff whose by-id question was not answered in
    /// time is refused; nothing was sent about the device.
    fn expire_asks(&mut self, now: u64) {
        let expired: Vec<PendingStart> = self.asks.values().filter(|p| p.deadline <= now).copied().collect();
        for pending in expired {
            let role = if pending.plan == Plan::Take { Role::Taker } else { Role::Releaser };
            self.asks.remove(&self.ids.as_ref().map_or(DeviceId([0; 16]), |ids| ids.id(pending.address)));
            self.events.push(RunnerEvent::Finished(Finished { id: pending.id, address: pending.address, role, outcome: Outcome::Refused(Reason::Timeout) }));
        }
    }

    fn lose_link(&mut self) {
        if !self.link_lost {
            log::warn!("the link to the peer is lost");
            self.link_lost = true;
            self.link.close();
            let now = self.now_ms();
            let actions = self.manager.link_lost(now);
            self.apply(actions);
            // Handoffs that waited for the peer's answer by id are over.
            for pending in std::mem::take(&mut self.asks).into_values() {
                let role = if pending.plan == Plan::Take { Role::Taker } else { Role::Releaser };
                self.events.push(RunnerEvent::Finished(Finished { id: pending.id, address: pending.address, role, outcome: Outcome::LinkLost }));
            }
            self.asked.clear();
        }
    }

    /// Says `Bye` and drops the link; running handoffs follow the
    /// link-loss rules (the releaser rolls back after `Released`). A
    /// hold-off of the phone handoff is not a running handoff: it keeps
    /// its window.
    pub fn close(&mut self) {
        if !self.link_lost {
            let _ = self.link.send(&Message::Bye);
            self.lose_link();
        }
    }

    /// Steps until `id` finished and nothing is in flight (a late device
    /// result may still need undoing), or `limit` passes.
    pub fn run_until_finished(&mut self, id: HandoffId, limit: Duration) -> Option<Finished> {
        let deadline = Instant::now() + limit;
        let mut result = None;
        while Instant::now() < deadline {
            for event in self.step(Duration::from_millis(50)) {
                if let RunnerEvent::Finished(f) = event {
                    if f.id == id {
                        result = Some(f);
                    }
                }
            }
            if result.is_some() && self.is_quiet() {
                break;
            }
        }
        result
    }
}

impl Phone {
    /// Keeps the registry in step with the machine: a hold-off that
    /// started is registered, one that ended is released, and one that
    /// another session ended is forgotten here. Returns what to tell the
    /// peer about the last kind.
    fn sync_hold_offs(&mut self, holdoffs: &HoldOffs, owner: u64) -> Vec<phone::Action> {
        let held: BTreeMap<DeviceAddress, HandoffId> = self.machine.holds().collect();
        let ended: Vec<DeviceAddress> = self.held.keys().filter(|a| !held.contains_key(*a)).copied().collect();
        for address in ended {
            holdoffs.release(address, owner);
            self.held.remove(&address);
        }
        let mut actions = Vec::new();
        for (address, request) in held {
            match self.held.get(&address).copied() {
                Some(_) if !holdoffs.is_ours(address, owner) => {
                    // Another session's request ended this hold-off.
                    actions.extend(self.machine.supersede(address));
                    self.held.remove(&address);
                }
                // The machine's request for the device changed: the
                // registry follows.
                Some(known) if known != request => {
                    if holdoffs.replace(address, HeldOff { owner, peer: self.peer, request }) {
                        self.held.insert(address, request);
                    } else {
                        actions.extend(self.machine.supersede(address));
                        self.held.remove(&address);
                    }
                }
                Some(_) => {}
                None => {
                    let off = HeldOff { owner, peer: self.peer, request };
                    if holdoffs.set(address, off) {
                        self.held.insert(address, request);
                    } else {
                        actions.extend(self.machine.supersede(address));
                    }
                }
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests;

/// One line for the user about a finished handoff.
pub fn describe(outcome: Outcome, role: Role) -> String {
    match (outcome, role) {
        (Outcome::Moved, Role::Taker) => "the device is now connected here".into(),
        (Outcome::Moved, Role::Releaser) => "the device moved to the peer".into(),
        (Outcome::Refused(reason), _) => format!("refused: {reason}; nothing changed"),
        (Outcome::TimedOut, _) => "timed out before anything changed".into(),
        (Outcome::TakeFailed(reason), _) => format!("could not connect here ({reason}); the peer reconnects it"),
        (Outcome::RolledBack, _) => "the peer could not take it; it is connected here again".into(),
        (Outcome::RollbackFailed, _) => {
            "the peer could not take it and reconnecting here failed: the device may be connected nowhere; connect it in System Settings > Bluetooth".into()
        }
        (Outcome::Conflict, _) => "the peer started a handoff of the same device at the same time and won".into(),
        (Outcome::Cancelled(reason), _) => format!("cancelled ({reason})"),
        (Outcome::LinkLost, _) => "the connection to the peer dropped before anything changed".into(),
    }
}

/// Messages at debug level, without the keep-alive pings.
fn log_message(direction: &str, message: &Message) {
    if !matches!(message, Message::Ping { .. } | Message::Pong { .. }) && log::log_enabled!(log::Level::Debug) {
        let mut text = format!("{message:?}");
        if text.len() > 300 {
            let mut end = 300;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
        }
        log::debug!("{direction} {text}");
    }
}
