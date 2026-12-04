//! Drives a [`HandoffManager`] over an established [`Link`]: device calls
//! run on worker threads (IOBluetooth blocks for seconds), deadlines fire
//! from a monotonic clock, `DeviceQuery` and `Ping` are answered. Over a
//! link of protocol version 2 or later it also serves the phone handoff
//! ([`PhoneHandoff`]): the device list, release to the peer and take-back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::claims::{DeviceClaims, HoldOffs};
use super::link::Link;
use crate::device::{DeviceEntry, DeviceId, DeviceIds};
use crate::handoff::phone::{self, PhoneHandoff};
use crate::handoff::{Action, DeviceOp, HandoffManager, Outcome, Role, Timeouts};
use crate::message::{DeviceEvent, PHONE_HANDOFF_VERSION};
use crate::{DeviceAddress, DeviceControl, DeviceError, DeviceInfo, DeviceKind, HandoffId, Message, Reason};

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
    /// The peer's answer to a `DeviceQuery`.
    DeviceState { address: DeviceAddress, paired: bool, connected: bool },
    Phone(PhoneEvent),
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
}

/// The phone handoff of this session (`None` over a version 1 link).
struct Phone {
    ids: DeviceIds,
    machine: PhoneHandoff,
    holdoffs: HoldOffs,
    /// What this session registered in `holdoffs`.
    held: BTreeSet<DeviceAddress>,
    waiting: Vec<Waiting>,
    /// A worker is reading the device list.
    reading: bool,
    owner: u64,
}

impl Phone {
    /// Keeps the registry in step with the machine: a hold-off that
    /// started is registered, one that ended is released, and one that
    /// another session ended is forgotten here. Returns what to tell the
    /// peer about the last kind.
    fn sync_hold_offs(&mut self) -> Vec<phone::Action> {
        let held: BTreeSet<DeviceAddress> = self.machine.held_off().collect();
        let ended: Vec<DeviceAddress> = self.held.difference(&held).copied().collect();
        for address in ended {
            self.holdoffs.release(address, self.owner);
            self.held.remove(&address);
        }
        let mut actions = Vec::new();
        for address in held {
            if self.held.contains(&address) {
                if !self.holdoffs.is_ours(address, self.owner) {
                    actions.extend(self.machine.supersede(address));
                    self.held.remove(&address);
                }
            } else if self.holdoffs.set(address, self.owner) {
                self.held.insert(address);
            } else {
                actions.extend(self.machine.supersede(address));
            }
        }
        actions
    }
}

pub struct Runner {
    pub link: Link,
    pub manager: HandoffManager,
    devices: Arc<dyn DeviceControl>,
    results_tx: Sender<DeviceResult>,
    results_rx: Receiver<DeviceResult>,
    in_flight: BTreeMap<DeviceAddress, usize>,
    claims: DeviceClaims,
    owner: u64,
    claimed: BTreeSet<DeviceAddress>,
    phone: Option<Phone>,
    events: Vec<RunnerEvent>,
    started: Instant,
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
        Runner {
            link,
            manager,
            devices,
            results_tx,
            results_rx,
            in_flight: BTreeMap::new(),
            claims,
            owner,
            claimed: BTreeSet::new(),
            phone: None,
            events: Vec::new(),
            started: Instant::now(),
            link_lost: false,
            received: 0,
        }
    }

    /// Serves the phone handoff over this link, sharing the hold-offs of
    /// the node (`docs/phone-handoff.md`, section 6.2). Nothing happens
    /// over a version 1 link or before the handshake: an older peer never
    /// sees the version 2 messages.
    pub fn phone_handoff(mut self, holdoffs: HoldOffs, timeouts: Timeouts, timings: phone::Timings) -> Self {
        if self.link.version() >= PHONE_HANDOFF_VERSION {
            if let Some(peer) = self.link.peer() {
                let ids = DeviceIds::new(&peer.key);
                self.phone = Some(Phone {
                    machine: PhoneHandoff::new(ids.clone(), timeouts, timings),
                    ids,
                    holdoffs,
                    held: BTreeSet::new(),
                    waiting: Vec::new(),
                    reading: false,
                    owner: self.owner,
                });
            }
        }
        self
    }

    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Nothing running, nothing to wait for. A hold-off keeps the runner
    /// busy after the link is gone, so that it still runs its window.
    pub fn is_quiet(&self) -> bool {
        self.manager.is_idle() && self.in_flight.is_empty() && self.phone.as_ref().is_none_or(|p| p.machine.is_idle() && !p.reading && p.waiting.is_empty())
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
            let _ = self.link.send(message);
        }
    }

    /// Starts a handoff of `address` with the peer.
    pub fn start(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, plan: Plan) -> Result<(), Reason> {
        if self.link_lost {
            return Err(Reason::Cancelled);
        }
        if self.phone.as_ref().is_some_and(|p| p.machine.is_busy(address)) {
            return Err(Reason::Busy);
        }
        if !self.claims.try_claim(address, self.owner) {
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

    /// Runs a device call on a worker thread and reports it back.
    fn spawn_op(&mut self, id: HandoffId, address: DeviceAddress, op: DeviceOp) {
        *self.in_flight.entry(address).or_default() += 1;
        let devices = Arc::clone(&self.devices);
        let tx = self.results_tx.clone();
        std::thread::spawn(move || {
            let result = match op {
                DeviceOp::Connect => devices.connect(address),
                DeviceOp::Disconnect => devices.disconnect(address),
            };
            let _ = tx.send(DeviceResult::Op(id, address, op, result));
        });
    }

    fn apply_phone(&mut self, actions: Vec<phone::Action>) {
        for action in actions {
            match action {
                phone::Action::Send(message) => self.send(&message),
                phone::Action::Device { id, address, op } => self.spawn_op(id, address, op),
                phone::Action::Finished { id, address, request, outcome } => {
                    self.events.push(RunnerEvent::Phone(PhoneEvent::Finished { id, address, request, outcome }));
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
        self.with_phone(|runner, phone| {
            phone.waiting.push(waiting);
            if phone.reading {
                return;
            }
            phone.reading = true;
            let devices = Arc::clone(&runner.devices);
            let tx = runner.results_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(DeviceResult::List(devices.paired_devices()));
            });
        });
    }

    /// The device list is read: answer what waited for it.
    fn phone_listed(&mut self, result: Result<Vec<DeviceInfo>, DeviceError>) {
        let mut replies = Vec::new();
        let mut started = Vec::new();
        self.with_phone(|runner, phone| {
            phone.reading = false;
            let waiting = std::mem::take(&mut phone.waiting);
            let refuse = |id: HandoffId, device: DeviceId, reason: Reason| Message::DeviceEvent {
                id,
                device,
                event: DeviceEvent::Failed,
                reason: Some(reason),
            };
            match result {
                Ok(list) => {
                    for w in waiting {
                        match w {
                            Waiting::List => {
                                let devices = DeviceEntry::list(&phone.ids, &list);
                                replies.push(Message::Devices { problem: None, devices });
                            }
                            Waiting::Release { id, device } => match phone.ids.resolve(&list, device) {
                                None => replies.push(refuse(id, device, Reason::UnknownDevice)),
                                Some(info) => {
                                    let name = info.name.clone();
                                    if runner.phone_request(phone, id, info.address, device, phone::Request::Release, &mut replies) {
                                        started.push((id, info.address, phone::Request::Release, name));
                                    }
                                }
                            },
                            Waiting::Connect { id, device } => match phone.ids.resolve(&list, device) {
                                None => replies.push(refuse(id, device, Reason::UnknownDevice)),
                                Some(info) => {
                                    let name = info.name.clone();
                                    if runner.phone_request(phone, id, info.address, device, phone::Request::Connect, &mut replies) {
                                        started.push((id, info.address, phone::Request::Connect, name));
                                    }
                                }
                            },
                        }
                    }
                }
                // Without the list nothing can be resolved. Every request
                // is refused; a list request gets no answer (the peer asks
                // again).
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
    fn phone_request(&mut self, phone: &mut Phone, id: HandoffId, address: DeviceAddress, device: DeviceId, request: phone::Request, replies: &mut Vec<Message>) -> bool {
        // A release is already running while the device is held off, on
        // this session or on another one.
        let refused = request == phone::Request::Release && (phone.machine.is_held_off(address) || phone.holdoffs.is_held_off(address));
        if refused || !self.claims.try_claim(address, self.owner) {
            replies.push(Message::DeviceEvent { id, device, event: DeviceEvent::Failed, reason: Some(Reason::Busy) });
            self.events.push(RunnerEvent::Phone(PhoneEvent::Finished { id, address, request, outcome: phone::Outcome::Failed(Reason::Busy) }));
            return false;
        }
        // A take-back ends any hold-off: another session's here in the
        // registry, this session's own in the machine.
        if request == phone::Request::Connect && !phone.machine.is_held_off(address) {
            phone.holdoffs.take_any(address);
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

    /// `ReleaseReport`: the peer has the device, or gave it up.
    fn phone_report(&mut self, id: HandoffId, device: DeviceId, got: bool) {
        self.with_phone(|runner, phone| {
            // The request must be this session's, for that device.
            if !phone.machine.address_of(id).is_some_and(|a| phone.ids.id(a) == device) {
                return;
            }
            let actions = phone.machine.report(id, got, runner.now_ms());
            runner.apply_phone(actions);
        });
    }

    /// A Mac-to-Mac handoff takes `address`: its hold-off ends, here and
    /// in the registry.
    fn end_hold_off(&mut self, address: DeviceAddress) {
        self.with_phone(|runner, phone| {
            phone.holdoffs.take_any(address);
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
            let mut actions = phone.sync_hold_offs();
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
        self.received += 1;
        let now = self.now_ms();
        match message {
            Message::DeviceQuery { address } => {
                let reply = match self.devices.device(address) {
                    Ok(info) => Message::DeviceState { address, paired: info.paired, connected: info.connected },
                    Err(_) => Message::DeviceState { address, paired: false, connected: false },
                };
                self.send(&reply);
            }
            Message::DeviceState { address, paired, connected } => self.events.push(RunnerEvent::DeviceState { address, paired, connected }),
            Message::Ping { token } => self.send(&Message::Pong { token }),
            Message::Bye => self.lose_link(),
            Message::DeviceList => self.phone_ask(Waiting::List),
            Message::ReleaseToMe { id, device } => self.phone_ask(Waiting::Release { id, device }),
            Message::ConnectThere { id, device } => self.phone_ask(Waiting::Connect { id, device }),
            Message::ReleaseReport { id, device, got } => self.phone_report(id, device, got),
            Message::TakeRequest { id, address, .. } | Message::GiveOffer { id, address, .. } => {
                // Another session of this node, or a phone request, works on the device.
                if !self.claims.try_claim(address, self.owner) || self.phone.as_ref().is_some_and(|p| p.machine.is_busy(address)) {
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
                        synced.extend(phone.sync_hold_offs());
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
        self.phone_step();
        self.release_idle_claims();
        std::mem::take(&mut self.events)
    }

    fn lose_link(&mut self) {
        if !self.link_lost {
            self.link_lost = true;
            self.link.close();
            let now = self.now_ms();
            let actions = self.manager.link_lost(now);
            self.apply(actions);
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
