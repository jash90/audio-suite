//! Drives a [`HandoffManager`] over an established [`Link`]: device calls
//! run on worker threads (IOBluetooth blocks for seconds), deadlines fire
//! from a monotonic clock, `DeviceQuery` and `Ping` are answered.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::claims::DeviceClaims;
use super::link::Link;
use crate::handoff::{Action, DeviceOp, HandoffManager, Outcome, Role};
use crate::{DeviceAddress, DeviceControl, DeviceError, DeviceKind, HandoffId, Message, Reason};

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

/// What happened during a [`Runner::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    /// The peer started a handoff and this side went along.
    Started { id: HandoffId, address: DeviceAddress, role: Role },
    Finished(Finished),
    /// The peer's answer to a `DeviceQuery`.
    DeviceState { address: DeviceAddress, paired: bool, connected: bool },
}

type DeviceResult = (HandoffId, DeviceAddress, DeviceOp, Result<(), DeviceError>);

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
            events: Vec::new(),
            started: Instant::now(),
            link_lost: false,
            received: 0,
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Nothing running and nothing to wait for.
    pub fn is_quiet(&self) -> bool {
        self.manager.is_idle() && self.in_flight.is_empty()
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
        if !self.claims.try_claim(address, self.owner) {
            return Err(Reason::Busy);
        }
        self.claimed.insert(address);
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
                Action::Device { id, address, op } => {
                    *self.in_flight.entry(address).or_default() += 1;
                    let devices = Arc::clone(&self.devices);
                    let tx = self.results_tx.clone();
                    std::thread::spawn(move || {
                        let result = match op {
                            DeviceOp::Connect => devices.connect(address),
                            DeviceOp::Disconnect => devices.disconnect(address),
                        };
                        let _ = tx.send((id, address, op, result));
                    });
                }
                Action::Finished { id, address, role, outcome } => self.events.push(RunnerEvent::Finished(Finished { id, address, role, outcome })),
            }
        }
    }

    fn release_idle_claims(&mut self) {
        let idle: Vec<DeviceAddress> =
            self.claimed.iter().copied().filter(|a| !self.manager.is_busy(*a) && !self.in_flight.contains_key(a)).collect();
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
            Message::TakeRequest { id, address, .. } | Message::GiveOffer { id, address, .. } => {
                // Another session of this node works on the device.
                if !self.claims.try_claim(address, self.owner) {
                    self.send(&Message::Refused { id, reason: Reason::Busy });
                    return;
                }
                self.claimed.insert(address);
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
        while let Ok((id, address, op, result)) = self.results_rx.try_recv() {
            if let Some(n) = self.in_flight.get_mut(&address) {
                *n -= 1;
                if *n == 0 {
                    self.in_flight.remove(&address);
                }
            }
            let now = self.now_ms();
            let actions = self.manager.on_device_result(id, op, result, now);
            self.apply(actions);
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
    /// link-loss rules (the releaser rolls back after `Released`).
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
