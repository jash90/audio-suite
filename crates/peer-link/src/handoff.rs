//! The handoff state machine (`docs/m8-spec.md`, section 6): the releaser
//! releases, acknowledges with `Released`, the taker takes over; every wait
//! has a deadline, and the releaser rolls back when the taker cannot
//! finish.
//!
//! Sans I/O and clock-free: callers pass `now` in milliseconds on a
//! monotonic clock, run [`Action::Device`] operations (they may take
//! seconds) and feed the results back.

use std::collections::BTreeMap;

pub mod phone;

use crate::device::{DeviceAddress, DeviceError, DeviceKind};
use crate::message::{HandoffId, Message, Reason};
use crate::PeerId;

/// Deadlines in milliseconds. The taker's wait for `Released` must exceed
/// the releaser's disconnect budget, and the releaser's wait for `Taken`
/// must exceed the taker's connect budget, so the side that can roll back
/// is the last to give up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Releaser: `Ready` after `GiveOffer`.
    pub ready_ms: u64,
    /// Releaser: its own disconnect.
    pub release_ms: u64,
    /// Taker: `Released` after `TakeRequest`/`Ready`.
    pub await_released_ms: u64,
    /// Taker: its own connect.
    pub acquire_ms: u64,
    /// Releaser: `Taken` after `Released`.
    pub await_taken_ms: u64,
    /// Releaser: its own reconnect during rollback.
    pub reclaim_ms: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self { ready_ms: 10_000, release_ms: 8_000, await_released_ms: 15_000, acquire_ms: 15_000, await_taken_ms: 20_000, reclaim_ms: 15_000 }
    }
}

impl Timeouts {
    /// True when the ordering rules above hold.
    pub fn is_consistent(&self) -> bool {
        self.await_released_ms > self.release_ms && self.await_taken_ms > self.acquire_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceOp {
    Connect,
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Taker,
    Releaser,
}

/// How a handoff ended, from one side's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The device is now on the taker.
    Moved,
    /// Refused before anything changed (by the peer or by us).
    Refused(Reason),
    /// A wait before the release ran out; nothing changed.
    TimedOut,
    /// Taker: the connect failed or timed out; the releaser rolls back.
    TakeFailed(Reason),
    /// Releaser: the device is back here after a failed take-over.
    RolledBack,
    /// Releaser: the reconnect failed; the device may be connected nowhere.
    RollbackFailed,
    /// Both sides started a handoff of the device; the peer's won.
    Conflict,
    /// Cancelled before the release.
    Cancelled(Reason),
    /// The link to the peer dropped before the release.
    LinkLost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send(Message),
    Device { id: HandoffId, address: DeviceAddress, op: DeviceOp },
    Finished { id: HandoffId, address: DeviceAddress, role: Role, outcome: Outcome },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    // Releaser.
    AwaitReady { deadline: u64 },
    Releasing { deadline: u64, abandoned: bool },
    AwaitTaken { deadline: u64 },
    Reclaiming { deadline: u64 },
    // Taker.
    AwaitReleased { deadline: u64 },
    Acquiring { deadline: u64 },
    /// Gave up while the connect was still running; disconnect again if it
    /// succeeds late. The outcome is already reported.
    Undoing,
}

#[derive(Debug, Clone)]
struct Handoff {
    id: HandoffId,
    address: DeviceAddress,
    role: Role,
    local_initiated: bool,
    phase: Phase,
}

impl Handoff {
    fn deadline(&self) -> Option<u64> {
        match self.phase {
            Phase::AwaitReady { deadline }
            | Phase::Releasing { deadline, .. }
            | Phase::AwaitTaken { deadline }
            | Phase::Reclaiming { deadline }
            | Phase::AwaitReleased { deadline }
            | Phase::Acquiring { deadline } => Some(deadline),
            Phase::Undoing => None,
        }
    }

    /// Our own initiation, not yet answered: the window in which both sides
    /// can claim the same device.
    fn is_pending_claim(&self) -> bool {
        self.local_initiated && matches!(self.phase, Phase::AwaitReady { .. } | Phase::AwaitReleased { .. })
    }
}

/// All handoffs with one peer, at most one per device.
#[derive(Debug)]
pub struct HandoffManager {
    local: PeerId,
    peer: PeerId,
    timeouts: Timeouts,
    active: BTreeMap<DeviceAddress, Handoff>,
}

impl HandoffManager {
    pub fn new(local: PeerId, peer: PeerId, timeouts: Timeouts) -> Self {
        Self { local, peer, timeouts, active: BTreeMap::new() }
    }

    pub fn is_idle(&self) -> bool {
        self.active.is_empty()
    }

    /// A handoff of `address` is running (including undoing a late connect).
    pub fn is_busy(&self, address: DeviceAddress) -> bool {
        self.active.contains_key(&address)
    }

    /// The id of the running handoff of `address`.
    pub fn active_id(&self, address: DeviceAddress) -> Option<HandoffId> {
        self.active.get(&address).map(|h| h.id)
    }

    /// The earliest deadline, for the caller's timer.
    pub fn next_deadline(&self) -> Option<u64> {
        self.active.values().filter_map(Handoff::deadline).min()
    }

    /// Pull: ask the peer to release `address` to us.
    pub fn take(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, now: u64) -> Result<Vec<Action>, Reason> {
        if self.active.contains_key(&address) {
            return Err(Reason::Busy);
        }
        let deadline = now + self.timeouts.await_released_ms;
        self.active.insert(address, Handoff { id, address, role: Role::Taker, local_initiated: true, phase: Phase::AwaitReleased { deadline } });
        Ok(vec![Action::Send(Message::TakeRequest { id, address, kind })])
    }

    /// Push: offer to release `address` to the peer.
    pub fn give(&mut self, id: HandoffId, address: DeviceAddress, kind: DeviceKind, now: u64) -> Result<Vec<Action>, Reason> {
        if self.active.contains_key(&address) {
            return Err(Reason::Busy);
        }
        let deadline = now + self.timeouts.ready_ms;
        self.active.insert(address, Handoff { id, address, role: Role::Releaser, local_initiated: true, phase: Phase::AwaitReady { deadline } });
        Ok(vec![Action::Send(Message::GiveOffer { id, address, kind })])
    }

    /// The user cancels the handoff of `address` (only before the release
    /// has an effect; afterwards the handoff runs to its end).
    pub fn cancel(&mut self, address: DeviceAddress) -> Vec<Action> {
        let Some(h) = self.active.get(&address).cloned() else { return vec![] };
        match h.phase {
            Phase::AwaitReady { .. } | Phase::AwaitReleased { .. } => {
                self.active.remove(&address);
                vec![Action::Send(Message::Cancel { id: h.id, reason: Reason::Cancelled }), finished(&h, Outcome::Cancelled(Reason::Cancelled))]
            }
            _ => vec![],
        }
    }

    fn find(&self, id: HandoffId) -> Option<DeviceAddress> {
        self.active.values().find(|h| h.id == id).map(|h| h.address)
    }

    /// A message from the peer. Non-handoff messages are ignored.
    pub fn on_message(&mut self, message: &Message, now: u64) -> Vec<Action> {
        match *message {
            Message::TakeRequest { id, address, .. } => self.incoming_claim(id, address, Role::Releaser, now),
            Message::GiveOffer { id, address, .. } => self.incoming_claim(id, address, Role::Taker, now),
            Message::Ready { id } => self.update(id, |h, t| match h.phase {
                Phase::AwaitReady { .. } => {
                    h.phase = Phase::Releasing { deadline: now + t.release_ms, abandoned: false };
                    Step::Keep(vec![device(h, DeviceOp::Disconnect)])
                }
                _ => Step::Keep(vec![]),
            }),
            Message::Released { id } => self.update(id, |h, t| match h.phase {
                Phase::AwaitReleased { .. } => {
                    h.phase = Phase::Acquiring { deadline: now + t.acquire_ms };
                    Step::Keep(vec![device(h, DeviceOp::Connect)])
                }
                _ => Step::Keep(vec![]),
            }),
            Message::Taken { id } => self.update(id, |h, _| match h.phase {
                Phase::AwaitTaken { .. } => Step::Done(vec![], Outcome::Moved),
                _ => Step::Keep(vec![]),
            }),
            Message::TakeFailed { id, .. } => self.update(id, |h, t| match h.phase {
                Phase::AwaitTaken { .. } => reclaim(h, t, now),
                _ => Step::Keep(vec![]),
            }),
            Message::Refused { id, reason } => self.update(id, |h, _| match h.phase {
                Phase::AwaitReady { .. } | Phase::AwaitReleased { .. } => Step::Done(vec![], Outcome::Refused(reason)),
                _ => Step::Keep(vec![]),
            }),
            Message::Cancel { id, reason } => self.update(id, |h, t| match h.phase {
                Phase::AwaitReady { .. } | Phase::AwaitReleased { .. } => Step::Done(vec![], Outcome::Cancelled(reason)),
                Phase::Releasing { deadline, .. } => {
                    h.phase = Phase::Releasing { deadline, abandoned: true };
                    Step::Keep(vec![])
                }
                Phase::AwaitTaken { .. } => reclaim(h, t, now),
                _ => Step::Keep(vec![]),
            }),
            _ => vec![],
        }
    }

    fn incoming_claim(&mut self, id: HandoffId, address: DeviceAddress, role: Role, now: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(existing) = self.active.get(&address).cloned() {
            if existing.is_pending_claim() && self.local > self.peer {
                // Both claimed; the lower peer id wins and that is the peer.
                self.active.remove(&address);
                actions.push(finished(&existing, Outcome::Conflict));
            } else {
                let reason = if existing.is_pending_claim() { Reason::Conflict } else { Reason::Busy };
                return vec![Action::Send(Message::Refused { id, reason })];
            }
        }
        let mut h = Handoff { id, address, role, local_initiated: false, phase: Phase::Undoing };
        match role {
            Role::Releaser => {
                h.phase = Phase::Releasing { deadline: now + self.timeouts.release_ms, abandoned: false };
                actions.push(device(&h, DeviceOp::Disconnect));
            }
            Role::Taker => {
                h.phase = Phase::AwaitReleased { deadline: now + self.timeouts.await_released_ms };
                actions.push(Action::Send(Message::Ready { id }));
            }
        }
        self.active.insert(address, h);
        actions
    }

    /// The result of an [`Action::Device`] operation.
    pub fn on_device_result(&mut self, id: HandoffId, op: DeviceOp, result: Result<(), DeviceError>, now: u64) -> Vec<Action> {
        self.update(id, |h, t| match (h.phase, op) {
            (Phase::Releasing { abandoned: false, .. }, DeviceOp::Disconnect) => match result {
                Ok(()) => {
                    h.phase = Phase::AwaitTaken { deadline: now + t.await_taken_ms };
                    Step::Keep(vec![Action::Send(Message::Released { id: h.id })])
                }
                Err(e) => {
                    let reason = if e == DeviceError::NotConnected { Reason::NotHolder } else { Reason::DeviceError };
                    Step::Done(vec![Action::Send(Message::Refused { id: h.id, reason })], Outcome::Refused(reason))
                }
            },
            (Phase::Releasing { abandoned: true, .. }, DeviceOp::Disconnect) => match result {
                Ok(()) => reclaim(h, t, now),
                Err(_) => Step::Done(vec![], Outcome::Cancelled(Reason::Timeout)),
            },
            (Phase::Acquiring { .. }, DeviceOp::Connect) => match result {
                Ok(()) => Step::Done(vec![Action::Send(Message::Taken { id: h.id })], Outcome::Moved),
                Err(_) => Step::Done(
                    vec![Action::Send(Message::TakeFailed { id: h.id, reason: Reason::DeviceError })],
                    Outcome::TakeFailed(Reason::DeviceError),
                ),
            },
            (Phase::Undoing, DeviceOp::Connect) => match result {
                Ok(()) => Step::Silent(vec![device(h, DeviceOp::Disconnect)]),
                Err(_) => Step::Silent(vec![]),
            },
            (Phase::Reclaiming { .. }, DeviceOp::Connect) => match result {
                Ok(()) => Step::Done(vec![], Outcome::RolledBack),
                Err(_) => Step::Done(vec![], Outcome::RollbackFailed),
            },
            _ => Step::Keep(vec![]),
        })
    }

    /// Advances the clock; fires every deadline at or before `now`.
    pub fn tick(&mut self, now: u64) -> Vec<Action> {
        let due: Vec<HandoffId> = self.active.values().filter(|h| h.deadline().is_some_and(|d| d <= now)).map(|h| h.id).collect();
        let mut actions = Vec::new();
        for id in due {
            actions.extend(self.update(id, |h, t| match h.phase {
                Phase::AwaitReady { .. } => Step::Done(vec![Action::Send(Message::Cancel { id: h.id, reason: Reason::Timeout })], Outcome::TimedOut),
                Phase::AwaitReleased { .. } => {
                    Step::Done(vec![Action::Send(Message::Cancel { id: h.id, reason: Reason::Timeout })], Outcome::TimedOut)
                }
                Phase::Releasing { abandoned, .. } => {
                    // The disconnect is still running; it cannot be stopped.
                    // Tell the taker now, roll back if it succeeds late.
                    h.phase = Phase::Releasing { deadline: u64::MAX, abandoned: true };
                    let send = if abandoned { vec![] } else { vec![Action::Send(Message::Refused { id: h.id, reason: Reason::Timeout })] };
                    Step::Keep(send)
                }
                Phase::AwaitTaken { .. } => reclaim(h, t, now),
                Phase::Reclaiming { .. } => Step::Done(vec![], Outcome::RollbackFailed),
                Phase::Acquiring { .. } => {
                    h.phase = Phase::Undoing;
                    Step::Report(vec![Action::Send(Message::TakeFailed { id: h.id, reason: Reason::Timeout })], Outcome::TakeFailed(Reason::Timeout))
                }
                Phase::Undoing => Step::Keep(vec![]),
            }));
        }
        actions
    }

    /// The connection to the peer dropped; later `Send` actions are moot.
    pub fn link_lost(&mut self, now: u64) -> Vec<Action> {
        let ids: Vec<HandoffId> = self.active.values().map(|h| h.id).collect();
        let mut actions = Vec::new();
        for id in ids {
            actions.extend(self.update(id, |h, t| match h.phase {
                Phase::AwaitReady { .. } | Phase::AwaitReleased { .. } => Step::Done(vec![], Outcome::LinkLost),
                Phase::Releasing { deadline, .. } => {
                    h.phase = Phase::Releasing { deadline, abandoned: true };
                    Step::Keep(vec![])
                }
                Phase::AwaitTaken { .. } => reclaim(h, t, now),
                _ => Step::Keep(vec![]),
            }));
        }
        actions
    }

    fn update(&mut self, id: HandoffId, f: impl FnOnce(&mut Handoff, &Timeouts) -> Step) -> Vec<Action> {
        let Some(address) = self.find(id) else { return vec![] };
        let timeouts = self.timeouts;
        let h = self.active.get_mut(&address).expect("found above");
        match f(h, &timeouts) {
            Step::Keep(actions) => actions,
            Step::Report(mut actions, outcome) => {
                actions.push(finished(h, outcome));
                actions
            }
            Step::Done(mut actions, outcome) => {
                let h = self.active.remove(&address).expect("found above");
                actions.push(finished(&h, outcome));
                actions
            }
            Step::Silent(actions) => {
                self.active.remove(&address);
                actions
            }
        }
    }
}

enum Step {
    /// Stay active.
    Keep(Vec<Action>),
    /// Report the outcome but stay active (a device call is still running).
    Report(Vec<Action>, Outcome),
    /// Report the outcome and forget the handoff.
    Done(Vec<Action>, Outcome),
    /// Forget the handoff without a report (already reported).
    Silent(Vec<Action>),
}

fn device(h: &Handoff, op: DeviceOp) -> Action {
    Action::Device { id: h.id, address: h.address, op }
}

fn finished(h: &Handoff, outcome: Outcome) -> Action {
    Action::Finished { id: h.id, address: h.address, role: h.role, outcome }
}

fn reclaim(h: &mut Handoff, t: &Timeouts, now: u64) -> Step {
    h.phase = Phase::Reclaiming { deadline: now + t.reclaim_ms };
    Step::Keep(vec![device(h, DeviceOp::Connect)])
}

#[cfg(test)]
mod tests;
