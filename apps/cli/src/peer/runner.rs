//! Drives a [`HandoffManager`] over an established [`Link`]: device calls
//! run on worker threads (IOBluetooth blocks for seconds), deadlines fire
//! from a monotonic clock, `DeviceQuery` and `Ping` are answered.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peer_link::handoff::{Action, DeviceOp, HandoffManager, Outcome, Role};
use peer_link::{DeviceAddress, DeviceControl, DeviceError, HandoffId, Message};

use super::link::Link;

/// A finished handoff as reported to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub id: HandoffId,
    pub address: DeviceAddress,
    pub role: Role,
    pub outcome: Outcome,
}

type DeviceResult = (HandoffId, DeviceOp, Result<(), DeviceError>);

pub struct Runner {
    pub link: Link,
    pub manager: HandoffManager,
    devices: Arc<dyn DeviceControl>,
    results_tx: Sender<DeviceResult>,
    results_rx: Receiver<DeviceResult>,
    in_flight: usize,
    started: Instant,
    link_lost: bool,
}

impl Runner {
    pub fn new(link: Link, manager: HandoffManager, devices: Arc<dyn DeviceControl>) -> Self {
        let (results_tx, results_rx) = channel();
        Runner { link, manager, devices, results_tx, results_rx, in_flight: 0, started: Instant::now(), link_lost: false }
    }

    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Nothing running and nothing to wait for.
    pub fn is_quiet(&self) -> bool {
        self.manager.is_idle() && self.in_flight == 0
    }

    pub fn link_lost(&self) -> bool {
        self.link_lost
    }

    pub fn apply(&mut self, actions: Vec<Action>, finished: &mut Vec<Finished>) {
        for action in actions {
            match action {
                Action::Send(message) => {
                    if !self.link_lost {
                        let _ = self.link.send(&message);
                    }
                }
                Action::Device { id, address, op } => {
                    self.in_flight += 1;
                    let devices = Arc::clone(&self.devices);
                    let tx = self.results_tx.clone();
                    std::thread::spawn(move || {
                        let result = match op {
                            DeviceOp::Connect => devices.connect(address),
                            DeviceOp::Disconnect => devices.disconnect(address),
                        };
                        let _ = tx.send((id, op, result));
                    });
                }
                Action::Finished { id, address, role, outcome } => finished.push(Finished { id, address, role, outcome }),
            }
        }
    }

    /// One turn: device results, at most one message (waiting up to
    /// `wait`), deadlines. Returns handoffs that finished in this turn.
    pub fn step(&mut self, wait: Duration) -> Vec<Finished> {
        let mut finished = Vec::new();
        while let Ok((id, op, result)) = self.results_rx.try_recv() {
            self.in_flight -= 1;
            let now = self.now_ms();
            let actions = self.manager.on_device_result(id, op, result, now);
            self.apply(actions, &mut finished);
        }
        if self.link_lost {
            std::thread::sleep(wait.min(Duration::from_millis(20)));
        } else {
            match self.link.recv(wait) {
                Ok(Some(message)) => {
                    let now = self.now_ms();
                    match &message {
                        Message::DeviceQuery { address } => {
                            let reply = match self.devices.device(*address) {
                                Ok(info) => Message::DeviceState { address: *address, paired: info.paired, connected: info.connected },
                                Err(_) => Message::DeviceState { address: *address, paired: false, connected: false },
                            };
                            let _ = self.link.send(&reply);
                        }
                        Message::Ping { token } => {
                            let _ = self.link.send(&Message::Pong { token: *token });
                        }
                        Message::Bye => self.lose_link(&mut finished),
                        _ => {
                            let actions = self.manager.on_message(&message, now);
                            self.apply(actions, &mut finished);
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => self.lose_link(&mut finished),
            }
        }
        let now = self.now_ms();
        let actions = self.manager.tick(now);
        self.apply(actions, &mut finished);
        finished
    }

    fn lose_link(&mut self, finished: &mut Vec<Finished>) {
        if !self.link_lost {
            self.link_lost = true;
            let now = self.now_ms();
            let actions = self.manager.link_lost(now);
            self.apply(actions, finished);
        }
    }

    /// Steps until `id` finished and nothing is in flight (a late device
    /// result may still need undoing), or `limit` passes.
    pub fn run_until_finished(&mut self, id: HandoffId, limit: Duration) -> Option<Finished> {
        let deadline = Instant::now() + limit;
        let mut result = None;
        while Instant::now() < deadline {
            for f in self.step(Duration::from_millis(50)) {
                if f.id == id {
                    result = Some(f);
                }
            }
            if result.is_some() && self.is_quiet() {
                break;
            }
        }
        result
    }
}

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
