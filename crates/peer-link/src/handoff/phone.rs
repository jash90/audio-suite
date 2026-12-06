//! The phone variant of a handoff (`docs/phone-handoff.md`, section 6):
//! for a peer that cannot connect a Bluetooth audio device itself (iOS
//! has no public API for that). To send a device there this side only
//! disconnects it and keeps it from snapping back for a while, and the
//! peer reports whether it got the device. To get it back the peer asks
//! and this side connects it.
//!
//! Sans I/O and clock-free like the parent module: `now` is milliseconds
//! on a monotonic clock, device calls come out as [`Action::Device`] and
//! their results go into [`PhoneHandoff::on_device_result`]. Whether a
//! held-off device is connected here is read by the caller and passed to
//! [`PhoneHandoff::observed`].

use std::collections::{BTreeMap, VecDeque};

use crate::device::{DeviceAddress, DeviceError, DeviceIds};
use crate::handoff::{DeviceOp, Timeouts};
use crate::message::{DeviceEvent, HandoffId, Message, Reason};

/// What the peer asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// `ReleaseToMe`: disconnect it here; the peer takes it.
    Release,
    /// `ConnectThere`: connect it here.
    Connect,
}

/// How a request ended on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The peer reported the device connected there.
    MovedToPeer,
    /// Released and kept away to the end of the window; the peer did not
    /// say whether it got the device.
    Released,
    /// Released, and the hold-off was ended before the peer reported: by
    /// its take-back, by a Mac-to-Mac handoff or by a newer session.
    Interrupted,
    /// Connected here again: the peer gave up, or it asked for the device.
    BackHere,
    /// The peer gave up and reconnecting here failed: the device may be
    /// connected nowhere.
    Nowhere,
    /// The request failed and nothing changed here.
    Failed(Reason),
}

/// Timings in milliseconds; the device calls use the budgets of
/// [`Timeouts`] (`release_ms` for a disconnect, `acquire_ms` and
/// `reclaim_ms` for a connect).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// How long a released device is kept from connecting here again.
    /// The window restarts each time it comes back and is disconnected
    /// again.
    pub hold_off_ms: u64,
    /// How often the connection state of a held-off device is read.
    pub poll_ms: u64,
}

impl Default for Timings {
    fn default() -> Self {
        Self { hold_off_ms: 30_000, poll_ms: 500 }
    }
}

/// However often a device comes back, one hold-off ends after this many
/// windows: the user may want it here after all.
pub const HOLD_OFF_MAX_WINDOWS: u64 = 4;

/// How many finished request ids the machine remembers, to refuse a
/// reused id. A peer that reuses ids from further back than this is
/// buggy beyond what the Mac can tell.
pub const REMEMBERED_REQUESTS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// A `DeviceEvent` for the peer about the request `id`.
    Send(Message),
    Device { id: HandoffId, address: DeviceAddress, op: DeviceOp },
    /// The request is over. A later `Finished` with the same id corrects
    /// an outcome that a late device call changed.
    Finished { id: HandoffId, address: DeviceAddress, request: Request, outcome: Outcome },
}

/// The device call the machine waits for on account of a request, while
/// that request still stands ([`PhoneHandoff::pending`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    pub address: DeviceAddress,
    pub op: DeviceOp,
    /// When the machine gives the call up.
    pub deadline: u64,
    /// The deadline passed: the request was reported as timed out, and
    /// the call's late result is still welcome.
    pub abandoned: bool,
}

/// The window in which a released device is disconnected again if it
/// connects here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hold {
    id: HandoffId,
    until: u64,
    hard_until: u64,
    next_poll: u64,
}

/// A device call in flight. `abandoned`: its deadline passed and the
/// peer was told; the entry stays until the call returns, so that its
/// late result becomes the matching event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Release { id: HandoffId, deadline: u64, abandoned: bool, report: Option<bool> },
    Rekeep { id: HandoffId, deadline: u64, abandoned: bool, report: Option<bool> },
    Reclaim { id: HandoffId, deadline: u64, abandoned: bool },
    Connect { id: HandoffId, deadline: u64, abandoned: bool },
}

impl Call {
    fn id(self) -> HandoffId {
        match self {
            Call::Release { id, .. } | Call::Rekeep { id, .. } | Call::Reclaim { id, .. } | Call::Connect { id, .. } => id,
        }
    }

    fn op(self) -> DeviceOp {
        match self {
            Call::Release { .. } | Call::Rekeep { .. } => DeviceOp::Disconnect,
            Call::Reclaim { .. } | Call::Connect { .. } => DeviceOp::Connect,
        }
    }

    fn request(self) -> Request {
        match self {
            Call::Connect { .. } => Request::Connect,
            _ => Request::Release,
        }
    }

    fn deadline(self) -> u64 {
        match self {
            Call::Release { deadline, .. } | Call::Rekeep { deadline, .. } | Call::Reclaim { deadline, .. } | Call::Connect { deadline, .. } => deadline,
        }
    }

    fn is_abandoned(self) -> bool {
        match self {
            Call::Release { abandoned, .. } | Call::Rekeep { abandoned, .. } | Call::Reclaim { abandoned, .. } | Call::Connect { abandoned, .. } => abandoned,
        }
    }

    fn abandon(self) -> Self {
        match self {
            Call::Release { id, deadline, report, .. } => Call::Release { id, deadline, abandoned: true, report },
            Call::Rekeep { id, deadline, report, .. } => Call::Rekeep { id, deadline, abandoned: true, report },
            Call::Reclaim { id, deadline, .. } => Call::Reclaim { id, deadline, abandoned: true },
            Call::Connect { id, deadline, .. } => Call::Connect { id, deadline, abandoned: true },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    hold: Option<Hold>,
    call: Option<Call>,
}

impl Entry {
    /// The request the entry serves: the hold-off's, or else the call's.
    fn id(&self) -> Option<HandoffId> {
        self.hold.map(|h| h.id).or_else(|| self.call.map(Call::id))
    }

    /// Whether the call still belongs to a living request. A re-keep
    /// exists only for a hold-off that is still on; after the hold-off
    /// was ended by another request, its call is at most still running.
    fn stands(&self, call: Call) -> bool {
        match call {
            Call::Rekeep { id, .. } => self.hold.is_some_and(|h| h.id == id),
            _ => self.hold.is_none(),
        }
    }
}

/// All phone handoffs of one session, at most one per device.
#[derive(Debug)]
pub struct PhoneHandoff {
    /// Turns an address into the id the peer knows the device by.
    ids: DeviceIds,
    timeouts: Timeouts,
    timings: Timings,
    devices: BTreeMap<DeviceAddress, Entry>,
    /// The ids of requests that ended, newest last.
    done: VecDeque<HandoffId>,
}

impl PhoneHandoff {
    pub fn new(ids: DeviceIds, timeouts: Timeouts, timings: Timings) -> Self {
        Self { ids, timeouts, timings, devices: BTreeMap::new(), done: VecDeque::new() }
    }

    /// True for the id of a request that ended, or that was refused.
    /// A request id is used once: the same id again is refused as busy.
    pub fn is_done(&self, id: HandoffId) -> bool {
        self.done.contains(&id)
    }

    /// A device call for `address` is running (a Mac-to-Mac handoff of it
    /// waits, or is refused).
    pub fn is_busy(&self, address: DeviceAddress) -> bool {
        self.devices.get(&address).is_some_and(|e| e.call.is_some())
    }

    /// `address` is kept from connecting here.
    pub fn is_held_off(&self, address: DeviceAddress) -> bool {
        self.devices.get(&address).is_some_and(|e| e.hold.is_some())
    }

    pub fn is_idle(&self) -> bool {
        self.devices.is_empty()
    }

    /// The devices held off now, with the request that asked for each.
    pub fn holds(&self) -> impl Iterator<Item = (DeviceAddress, HandoffId)> + '_ {
        self.devices.iter().filter_map(|(a, e)| e.hold.map(|h| (*a, h.id)))
    }

    /// True when the device call of the request `id` was given up on,
    /// because it did not return in time (its result is still welcome).
    pub fn abandoned(&self, id: HandoffId) -> bool {
        self.devices.values().any(|e| e.call.is_some_and(|c| c.id() == id && c.is_abandoned()))
    }

    /// The device call the machine waits for on account of the request
    /// `id`, if that request still stands: a call the runner could not
    /// start at once must not be started after its hold-off or request
    /// was ended meanwhile.
    pub fn pending(&self, id: HandoffId) -> Option<Pending> {
        let (address, entry) = self.devices.iter().find(|(_, e)| e.call.is_some_and(|c| c.id() == id && e.stands(c)))?;
        let call = entry.call?;
        Some(Pending { address: *address, op: call.op(), deadline: call.deadline(), abandoned: call.is_abandoned() })
    }

    /// The device of the request `id`.
    pub fn address_of(&self, id: HandoffId) -> Option<DeviceAddress> {
        self.devices.iter().find(|(_, e)| e.id() == Some(id)).map(|(a, _)| *a)
    }

    /// Held-off devices whose connection state is due to be read.
    pub fn polls_due(&self, now: u64) -> impl Iterator<Item = DeviceAddress> + '_ {
        self.devices.iter().filter(move |(_, e)| e.call.is_none() && e.hold.is_some_and(|h| h.next_poll <= now)).map(|(a, _)| *a)
    }

    /// `ReleaseToMe`: disconnect `address` here and keep it away.
    pub fn release(&mut self, id: HandoffId, address: DeviceAddress, now: u64) -> Vec<Action> {
        // One request per device; a call that is still running blocks
        // even after its request was reported as timed out, since it can
        // still change the device. An id that was used before is refused
        // too: its record on this computer must keep its real end.
        if self.devices.contains_key(&address) || self.is_done(id) {
            return self.refused_busy(id, address, Request::Release);
        }
        let call = Call::Release { id, deadline: now + self.timeouts.release_ms, abandoned: false, report: None };
        self.devices.insert(address, Entry { hold: None, call: Some(call) });
        vec![Action::Device { id, address, op: DeviceOp::Disconnect }]
    }

    /// `ConnectThere`: connect `address` here. A hold-off of it ends.
    pub fn connect(&mut self, id: HandoffId, address: DeviceAddress, now: u64) -> Vec<Action> {
        if self.devices.get(&address).is_some_and(|e| e.call.is_some()) || self.is_done(id) {
            return self.refused_busy(id, address, Request::Connect);
        }
        let mut actions = Vec::new();
        if let Some(hold) = self.devices.get(&address).and_then(|e| e.hold) {
            actions.push(self.notify(hold.id, address, DeviceEvent::HoldOffEnded, None));
            actions.push(self.finished(hold.id, address, Request::Release, Outcome::Interrupted));
        }
        let call = Call::Connect { id, deadline: now + self.timeouts.acquire_ms, abandoned: false };
        let entry = self.devices.entry(address).or_insert(Entry { hold: None, call: None });
        entry.hold = None;
        entry.call = Some(call);
        actions.push(Action::Device { id, address, op: DeviceOp::Connect });
        actions
    }

    /// `ReleaseReport` for the request `id`: the peer has the device
    /// (`got`) or gave it up. Other requests are ignored.
    pub fn report(&mut self, id: HandoffId, got: bool, now: u64) -> Vec<Action> {
        let Some(&address) = self.devices.iter().find(|(_, e)| e.id() == Some(id)).map(|(a, _)| a) else { return vec![] };
        let entry = &self.devices[&address];
        match entry.call {
            // A disconnect is running: the report is acted on when it
            // returns.
            Some(Call::Release { .. }) | Some(Call::Rekeep { .. }) => {
                match &mut self.devices.get_mut(&address).expect("found above").call {
                    Some(Call::Release { report, .. }) | Some(Call::Rekeep { report, .. }) => *report = Some(got),
                    _ => {}
                }
                vec![]
            }
            Some(_) => vec![],
            None => {
                let Some(hold) = entry.hold.filter(|h| h.id == id) else { return vec![] };
                if got {
                    self.devices.remove(&address);
                    vec![self.finished(id, address, Request::Release, Outcome::MovedToPeer)]
                } else {
                    let mut actions = Vec::new();
                    self.reclaim(address, hold.id, &mut actions, now);
                    actions
                }
            }
        }
    }

    /// The result of an [`Action::Device`] call.
    pub fn on_device_result(&mut self, id: HandoffId, address: DeviceAddress, op: DeviceOp, result: Result<(), DeviceError>, now: u64) -> Vec<Action> {
        if !self.devices.get(&address).is_some_and(|e| e.call.is_some_and(|c| c.id() == id && c.op() == op)) {
            return vec![];
        }
        let entry = self.devices.get_mut(&address).expect("checked above");
        let call = entry.call.take().expect("checked above");
        let mut actions = Vec::new();
        match call {
            Call::Release { report, abandoned, .. } => match result {
                Ok(()) if !abandoned => {
                    self.start_hold(address, id, now);
                    actions.push(self.notify(id, address, DeviceEvent::Released, None));
                    self.settled(address, report, now, &mut actions);
                }
                // The peer was told the request failed, so put the device
                // back, unless the peer has it after all.
                Ok(()) if report == Some(true) => {
                    self.devices.remove(&address);
                    actions.push(self.finished(id, address, Request::Release, Outcome::MovedToPeer));
                }
                Ok(()) => self.reclaim(address, id, &mut actions, now),
                // Nothing to close here because the device left for the
                // peer, which said so: it moved, as after a disconnect.
                Err(DeviceError::NotConnected) if report == Some(true) => {
                    self.devices.remove(&address);
                    actions.push(self.finished(id, address, Request::Release, Outcome::MovedToPeer));
                }
                Err(e) => {
                    self.devices.remove(&address);
                    if !abandoned {
                        let reason = failure(&e);
                        actions.push(self.notify(id, address, DeviceEvent::Failed, Some(reason)));
                        actions.push(self.finished(id, address, Request::Release, Outcome::Failed(reason)));
                    }
                }
            },
            Call::Rekeep { report, abandoned, .. } => match result {
                Ok(()) | Err(DeviceError::NotConnected) if !abandoned && self.devices.get(&address).is_some_and(|e| e.hold.is_none()) => {
                    // The hold-off was ended meanwhile (another handoff or
                    // session took the device): nothing left to say.
                    self.devices.remove(&address);
                }
                Ok(()) | Err(DeviceError::NotConnected) if !abandoned => {
                    if self.refresh_hold(address, now) {
                        actions.push(self.notify(id, address, DeviceEvent::KeptAway, None));
                        self.settled(address, report, now, &mut actions);
                    } else {
                        self.devices.remove(&address);
                        actions.push(self.notify(id, address, DeviceEvent::HoldOffEnded, None));
                        actions.push(self.finished(id, address, Request::Release, Outcome::Released));
                    }
                }
                // The peer was told the request failed. The device is away
                // now, or here to stay: nothing left to report.
                Ok(()) | Err(DeviceError::NotConnected) => {
                    self.devices.remove(&address);
                }
                Err(e) => {
                    self.devices.remove(&address);
                    if !abandoned {
                        let reason = failure(&e);
                        actions.push(self.notify(id, address, DeviceEvent::Failed, Some(reason)));
                        actions.push(self.finished(id, address, Request::Release, Outcome::Failed(reason)));
                    }
                }
            },
            Call::Reclaim { abandoned, .. } => {
                self.devices.remove(&address);
                match result {
                    // Also after a timeout: the device is here after all.
                    Ok(()) => {
                        actions.push(self.notify(id, address, DeviceEvent::BackOnMac, None));
                        actions.push(self.finished(id, address, Request::Release, Outcome::BackHere));
                    }
                    // `Nowhere` was said when the deadline passed.
                    Err(_) if abandoned => {}
                    Err(_) => {
                        actions.push(self.notify(id, address, DeviceEvent::Nowhere, None));
                        actions.push(self.finished(id, address, Request::Release, Outcome::Nowhere));
                    }
                }
            }
            Call::Connect { abandoned, .. } => {
                self.devices.remove(&address);
                match result {
                    // Also after a timeout: the device is here, which is
                    // what the peer asked for.
                    Ok(()) => {
                        actions.push(self.notify(id, address, DeviceEvent::Connected, None));
                        actions.push(self.finished(id, address, Request::Connect, Outcome::BackHere));
                    }
                    Err(e) if !abandoned => {
                        let reason = failure(&e);
                        actions.push(self.notify(id, address, DeviceEvent::Failed, Some(reason)));
                        actions.push(self.finished(id, address, Request::Connect, Outcome::Failed(reason)));
                    }
                    Err(_) => {}
                }
            }
        }
        actions
    }

    /// The peer gave a release up on another session of this computer,
    /// which no longer exists: reconnect the device here, as the release's
    /// own session would have ([`Self::report`]). Does nothing when this
    /// session works on the device already.
    pub fn resume_rollback(&mut self, id: HandoffId, address: DeviceAddress, now: u64) -> Vec<Action> {
        if self.devices.contains_key(&address) || self.is_done(id) {
            return vec![];
        }
        let call = Call::Reclaim { id, deadline: now + self.timeouts.reclaim_ms, abandoned: false };
        self.devices.insert(address, Entry { hold: None, call: Some(call) });
        vec![Action::Device { id, address, op: DeviceOp::Connect }]
    }

    /// What a read of the connection state of a held-off device found.
    pub fn observed(&mut self, address: DeviceAddress, connected: bool, now: u64) -> Vec<Action> {
        let Some(entry) = self.devices.get_mut(&address) else { return vec![] };
        let Some(hold) = entry.hold.as_mut() else { return vec![] };
        if entry.call.is_some() {
            return vec![];
        }
        hold.next_poll = now + self.timings.poll_ms;
        if !connected {
            return vec![];
        }
        let id = hold.id;
        entry.call = Some(Call::Rekeep { id, deadline: now + self.timeouts.release_ms, abandoned: false, report: None });
        vec![Action::Device { id, address, op: DeviceOp::Disconnect }]
    }

    /// Advances the clock: device calls and hold-off windows that ran out.
    pub fn tick(&mut self, now: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        let calls: Vec<DeviceAddress> =
            self.devices.iter().filter(|(_, e)| e.call.is_some_and(|c| !c.is_abandoned() && c.deadline() <= now)).map(|(a, _)| *a).collect();
        for address in calls {
            let entry = self.devices.get_mut(&address).expect("collected above");
            let call = entry.call.take().expect("collected above").abandon();
            entry.call = Some(call);
            let id = call.id();
            match call {
                // The disconnect is still running and cannot be stopped;
                // its hold-off ends with the request.
                Call::Rekeep { .. } => {
                    entry.hold = None;
                    self.timed_out(id, address, Request::Release, &mut actions);
                }
                Call::Reclaim { .. } => {
                    actions.push(self.notify(id, address, DeviceEvent::Nowhere, None));
                    actions.push(self.finished(id, address, Request::Release, Outcome::Nowhere));
                }
                call => self.timed_out(id, address, call.request(), &mut actions),
            }
        }
        let windows: Vec<DeviceAddress> = self.devices.iter().filter(|(_, e)| e.call.is_none() && e.hold.is_some_and(|h| h.until <= now)).map(|(a, _)| *a).collect();
        for address in windows {
            let entry = self.devices.remove(&address).expect("collected above");
            let id = entry.hold.expect("collected above").id;
            actions.push(self.notify(id, address, DeviceEvent::HoldOffEnded, None));
            actions.push(self.finished(id, address, Request::Release, Outcome::Released));
        }
        actions
    }

    /// Another handoff takes `address` (Mac to Mac): its hold-off ends
    /// now. Nothing happens while a device call of a phone request runs;
    /// callers refuse the other handoff then ([`Self::is_busy`]).
    pub fn cancel(&mut self, address: DeviceAddress) -> Vec<Action> {
        let Some(entry) = self.devices.get(&address) else { return vec![] };
        if entry.call.is_some() {
            return vec![];
        }
        let entry = *entry;
        self.devices.remove(&address);
        match entry.hold {
            Some(hold) => vec![self.notify(hold.id, address, DeviceEvent::HoldOffEnded, None), self.finished(hold.id, address, Request::Release, Outcome::Interrupted)],
            None => vec![],
        }
    }

    /// Another session of this computer took over the hold-off of
    /// `address`: it ended here as well (the peer asked for that on the
    /// other session, or a Mac-to-Mac handoff took the device).
    pub fn supersede(&mut self, address: DeviceAddress) -> Vec<Action> {
        let Some(hold) = self.devices.get(&address).and_then(|e| e.hold) else { return vec![] };
        let actions = vec![self.notify(hold.id, address, DeviceEvent::HoldOffEnded, None), self.finished(hold.id, address, Request::Release, Outcome::Interrupted)];
        if let Some(entry) = self.devices.get_mut(&address) {
            entry.hold = None;
            if entry.call.is_none() {
                self.devices.remove(&address);
            }
        }
        actions
    }

    /// The request is over: the peer is told, and the id is remembered
    /// as used.
    fn refused_busy(&mut self, id: HandoffId, address: DeviceAddress, request: Request) -> Vec<Action> {
        let told = self.notify(id, address, DeviceEvent::Failed, Some(Reason::Busy));
        vec![told, self.finished(id, address, request, Outcome::Failed(Reason::Busy))]
    }

    /// A `DeviceEvent` for the peer about `address`.
    fn notify(&self, id: HandoffId, address: DeviceAddress, event: DeviceEvent, reason: Option<Reason>) -> Action {
        Action::Send(Message::DeviceEvent { id, device: self.ids.id(address), event, reason })
    }

    /// A device call did not return in time: the request failed.
    fn timed_out(&mut self, id: HandoffId, address: DeviceAddress, request: Request, actions: &mut Vec<Action>) {
        actions.push(self.notify(id, address, DeviceEvent::Failed, Some(Reason::Timeout)));
        actions.push(self.finished(id, address, request, Outcome::Failed(Reason::Timeout)));
    }

    /// Reports that the request ended, and remembers its id as used.
    fn finished(&mut self, id: HandoffId, address: DeviceAddress, request: Request, outcome: Outcome) -> Action {
        if !self.done.contains(&id) {
            self.done.push_back(id);
            while self.done.len() > REMEMBERED_REQUESTS {
                self.done.remove(0);
            }
        }
        Action::Finished { id, address, request, outcome }
    }

    fn start_hold(&mut self, address: DeviceAddress, id: HandoffId, now: u64) {
        let hold = Hold {
            id,
            until: now + self.timings.hold_off_ms,
            hard_until: now + self.timings.hold_off_ms.saturating_mul(HOLD_OFF_MAX_WINDOWS),
            next_poll: now + self.timings.poll_ms,
        };
        if let Some(entry) = self.devices.get_mut(&address) {
            entry.hold = Some(hold);
        }
    }

    /// The device was disconnected again: the window starts anew, within
    /// the hard limit. False when the hold-off is over.
    fn refresh_hold(&mut self, address: DeviceAddress, now: u64) -> bool {
        let Some(entry) = self.devices.get_mut(&address) else { return false };
        let Some(hold) = entry.hold.as_mut() else { return false };
        if hold.hard_until <= now {
            entry.hold = None;
            return false;
        }
        hold.until = (now + self.timings.hold_off_ms).min(hold.hard_until);
        hold.next_poll = now + self.timings.poll_ms;
        true
    }

    /// After a disconnect: act on a report the peer gave meanwhile.
    fn settled(&mut self, address: DeviceAddress, report: Option<bool>, now: u64, actions: &mut Vec<Action>) {
        let Some(id) = self.devices.get(&address).and_then(|e| e.hold.map(|h| h.id)) else { return };
        match report {
            Some(true) => {
                self.devices.remove(&address);
                actions.push(self.finished(id, address, Request::Release, Outcome::MovedToPeer));
            }
            Some(false) => self.reclaim(address, id, actions, now),
            None => {}
        }
    }

    /// The peer gave up, or was told the request failed: connect the
    /// device here again.
    fn reclaim(&mut self, address: DeviceAddress, id: HandoffId, actions: &mut Vec<Action>, now: u64) {
        let Some(entry) = self.devices.get_mut(&address) else { return };
        entry.hold = None;
        entry.call = Some(Call::Reclaim { id, deadline: now + self.timeouts.reclaim_ms, abandoned: false });
        actions.push(Action::Device { id, address, op: DeviceOp::Connect });
    }
}

fn failure(error: &DeviceError) -> Reason {
    match error {
        DeviceError::NotConnected => Reason::NotHolder,
        DeviceError::NotPaired => Reason::NotPaired,
        DeviceError::Unknown => Reason::UnknownDevice,
        DeviceError::Os(_) | DeviceError::Unsupported | DeviceError::PoweredOff => Reason::DeviceError,
    }
}


#[cfg(test)]
mod tests;
