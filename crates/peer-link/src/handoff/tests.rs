//! Two managers wired back to back with fake devices and a virtual clock.

use super::*;
use crate::device::{DeviceControl, DeviceInfo, FakeDevices};

const LOW: PeerId = PeerId([0x10; 16]);
const HIGH: PeerId = PeerId([0xf0; 16]);
const KB: DeviceAddress = DeviceAddress([0x04, 0x52, 0xc7, 0, 0, 1]);

fn kb(connected: bool) -> DeviceInfo {
    DeviceInfo { address: KB, name: "Magic Keyboard".into(), kind: DeviceKind::Hid, paired: true, connected }
}

/// One side: its manager, its radio, device calls not yet answered.
struct Side {
    m: HandoffManager,
    dev: FakeDevices,
    /// When false, device calls wait in `pending` until `finish_ops`.
    instant: bool,
    pending: Vec<(HandoffId, DeviceAddress, DeviceOp)>,
    outcomes: Vec<(HandoffId, Role, Outcome)>,
}

struct World {
    sides: [Side; 2],
    /// (to side index, message)
    wire: Vec<(usize, Message)>,
    link_up: bool,
    now: u64,
    sent: Vec<(usize, Message)>,
}

impl World {
    /// Side 0 is `LOW`, side 1 is `HIGH`; the keyboard starts on `holder`.
    fn new(holder: usize) -> Self {
        let side = |me, peer, connected| Side {
            m: HandoffManager::new(me, peer, Timeouts::default()),
            dev: FakeDevices::new([kb(connected)]),
            instant: true,
            pending: vec![],
            outcomes: vec![],
        };
        World { sides: [side(LOW, HIGH, holder == 0), side(HIGH, LOW, holder == 1)], wire: vec![], link_up: true, now: 0, sent: vec![] }
    }

    fn apply(&mut self, at: usize, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Send(m) => {
                    if self.link_up {
                        self.sent.push((1 - at, m.clone()));
                        self.wire.push((1 - at, m));
                    }
                }
                Action::Device { id, address, op } => {
                    if self.sides[at].instant {
                        self.run_op(at, id, address, op);
                    } else {
                        self.sides[at].pending.push((id, address, op));
                    }
                }
                Action::Finished { id, role, outcome, .. } => self.sides[at].outcomes.push((id, role, outcome)),
            }
        }
    }

    fn run_op(&mut self, at: usize, id: HandoffId, address: DeviceAddress, op: DeviceOp) {
        let result = match op {
            DeviceOp::Connect => self.sides[at].dev.connect(address),
            DeviceOp::Disconnect => self.sides[at].dev.disconnect(address),
        };
        let now = self.now;
        let actions = self.sides[at].m.on_device_result(id, op, result, now);
        self.apply(at, actions);
    }

    /// Runs the held device calls of one side.
    fn finish_ops(&mut self, at: usize) {
        let ops = std::mem::take(&mut self.sides[at].pending);
        for (id, address, op) in ops {
            self.run_op(at, id, address, op);
        }
        self.deliver();
    }

    fn deliver(&mut self) {
        while !self.wire.is_empty() {
            let (to, m) = self.wire.remove(0);
            let now = self.now;
            let actions = self.sides[to].m.on_message(&m, now);
            self.apply(to, actions);
        }
    }

    fn take(&mut self, at: usize, id: u8) {
        let now = self.now;
        let actions = self.sides[at].m.take(HandoffId([id; 16]), KB, DeviceKind::Hid, now).unwrap();
        self.apply(at, actions);
    }

    fn give(&mut self, at: usize, id: u8) {
        let now = self.now;
        let actions = self.sides[at].m.give(HandoffId([id; 16]), KB, DeviceKind::Hid, now).unwrap();
        self.apply(at, actions);
    }

    fn advance(&mut self, ms: u64) {
        self.now += ms;
        for at in 0..2 {
            let now = self.now;
            let actions = self.sides[at].m.tick(now);
            self.apply(at, actions);
        }
        self.deliver();
    }

    fn drop_link(&mut self) {
        self.link_up = false;
        self.wire.clear();
        for at in 0..2 {
            let now = self.now;
            let actions = self.sides[at].m.link_lost(now);
            self.apply(at, actions);
        }
    }

    fn outcomes(&self, at: usize) -> Vec<Outcome> {
        self.sides[at].outcomes.iter().map(|o| o.2).collect()
    }

    fn on(&self, at: usize) -> bool {
        self.sides[at].dev.is_connected(KB)
    }

    fn idle(&self) -> bool {
        self.sides.iter().all(|s| s.m.is_idle())
    }
}

#[test]
fn default_timeouts_let_the_releaser_give_up_last() {
    assert!(Timeouts::default().is_consistent());
    assert!(!Timeouts { await_released_ms: 1, ..Timeouts::default() }.is_consistent());
}

#[test]
fn pull_moves_the_device() {
    let mut w = World::new(0);
    w.take(1, 1);
    w.deliver();
    assert!(!w.on(0) && w.on(1));
    assert_eq!(w.outcomes(0), vec![Outcome::Moved]);
    assert_eq!(w.outcomes(1), vec![Outcome::Moved]);
    assert_eq!(w.sides[0].outcomes[0].1, Role::Releaser);
    assert_eq!(w.sides[1].outcomes[0].1, Role::Taker);
    // The order on the wire is the spec's: request, released, taken.
    let kinds: Vec<&str> = w
        .sent
        .iter()
        .map(|(_, m)| match m {
            Message::TakeRequest { .. } => "take",
            Message::Released { .. } => "released",
            Message::Taken { .. } => "taken",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["take", "released", "taken"]);
    assert!(w.idle());
    // Release came before take-over.
    assert_eq!(w.sides[0].dev.calls(), vec!["disconnect 04:52:c7:00:00:01"]);
    assert_eq!(w.sides[1].dev.calls(), vec!["connect 04:52:c7:00:00:01"]);
}

#[test]
fn push_moves_the_device() {
    let mut w = World::new(0);
    w.give(0, 1);
    w.deliver();
    assert!(!w.on(0) && w.on(1));
    assert_eq!(w.outcomes(0), vec![Outcome::Moved]);
    assert_eq!(w.outcomes(1), vec![Outcome::Moved]);
    assert!(matches!(w.sent[1].1, Message::Ready { .. }));
}

#[test]
fn not_the_holder_refuses() {
    let mut w = World::new(1); // the taker already has it... and the "releaser" does not
    w.sides[1].dev.disconnect(KB).unwrap();
    w.take(1, 1);
    w.deliver();
    assert_eq!(w.outcomes(0), vec![Outcome::Refused(Reason::NotHolder)]);
    assert_eq!(w.outcomes(1), vec![Outcome::Refused(Reason::NotHolder)]);
    assert!(w.idle());
}

#[test]
fn release_failure_leaves_the_device_and_refuses() {
    let mut w = World::new(0);
    w.sides[0].dev.fail_disconnect(KB, DeviceError::Os(-1));
    w.take(1, 1);
    w.deliver();
    assert!(w.on(0));
    assert_eq!(w.outcomes(1), vec![Outcome::Refused(Reason::DeviceError)]);
}

#[test]
fn take_failure_rolls_back_on_the_releaser() {
    let mut w = World::new(0);
    w.sides[1].dev.fail_connect(KB, DeviceError::Os(-2));
    w.take(1, 1);
    w.deliver();
    assert!(w.on(0) && !w.on(1));
    assert_eq!(w.outcomes(1), vec![Outcome::TakeFailed(Reason::DeviceError)]);
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
    assert!(w.idle());
}

#[test]
fn failed_rollback_is_its_own_terminal_state() {
    let mut w = World::new(0);
    w.sides[1].dev.fail_connect(KB, DeviceError::Os(-2));
    w.take(1, 1);
    // Releaser's disconnect succeeds, then its reconnect fails.
    w.sides[0].dev.fail_connect(KB, DeviceError::Os(-3));
    w.deliver();
    assert!(!w.on(0) && !w.on(1));
    assert_eq!(w.outcomes(0), vec![Outcome::RollbackFailed]);
}

#[test]
fn taker_times_out_waiting_for_released_and_releaser_rolls_back() {
    let mut w = World::new(0);
    w.sides[0].instant = false; // the releaser's disconnect hangs
    w.take(1, 1);
    w.deliver();
    w.advance(Timeouts::default().release_ms);
    // Releaser gave up on its disconnect and told the taker.
    assert_eq!(w.outcomes(1), vec![Outcome::Refused(Reason::Timeout)]);
    // The disconnect completes late: the releaser reconnects.
    w.finish_ops(0);
    assert!(w.outcomes(0).is_empty());
    w.finish_ops(0);
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
    assert!(w.on(0) && w.idle());
}

#[test]
fn taker_gives_up_if_no_released_arrives() {
    let mut w = World::new(0);
    w.link_up = false; // the request never arrives, the link is not known to be lost
    w.take(1, 1);
    w.advance(Timeouts::default().await_released_ms - 1);
    assert!(w.outcomes(1).is_empty());
    w.advance(1);
    assert_eq!(w.outcomes(1), vec![Outcome::TimedOut]);
    assert!(w.on(0));
}

#[test]
fn timeout_mid_handoff_after_release_rolls_back() {
    // The taker's connect hangs past its budget: it reports TakeFailed,
    // the releaser reclaims, and the late connect on the taker is undone.
    let mut w = World::new(0);
    w.sides[1].instant = false;
    w.take(1, 1);
    w.deliver();
    assert!(!w.on(0));
    w.advance(Timeouts::default().acquire_ms);
    assert_eq!(w.outcomes(1), vec![Outcome::TakeFailed(Reason::Timeout)]);
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
    assert!(w.on(0));
    // Late success on the taker: disconnect again so the device is not on
    // both computers.
    w.finish_ops(1);
    w.finish_ops(1);
    assert!(!w.on(1) && w.on(0));
    assert_eq!(w.sides[1].dev.calls(), vec!["connect 04:52:c7:00:00:01", "disconnect 04:52:c7:00:00:01"]);
    assert_eq!(w.outcomes(1).len(), 1, "no second report");
    assert!(w.idle());
}

#[test]
fn releaser_reclaims_when_taken_never_arrives() {
    let mut w = World::new(0);
    w.sides[1].instant = false;
    w.take(1, 1);
    w.deliver();
    w.link_up = false; // messages from now on are lost silently
    w.finish_ops(1); // the taker connects; its Taken is lost
    assert!(w.on(1));
    assert_eq!(w.outcomes(1), vec![Outcome::Moved]);
    w.advance(Timeouts::default().await_taken_ms);
    // The releaser cannot know; it tries to reclaim. On a single-host
    // device the fake lets it connect too, which the spec accepts.
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
}

#[test]
fn link_loss_after_released_rolls_back() {
    let mut w = World::new(0);
    w.sides[1].instant = false;
    w.take(1, 1);
    w.deliver();
    w.drop_link();
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
    assert!(w.on(0));
}

#[test]
fn link_loss_before_release_ends_quietly() {
    let mut w = World::new(0);
    w.take(1, 1);
    w.drop_link();
    assert_eq!(w.outcomes(1), vec![Outcome::LinkLost]);
    assert!(w.on(0) && w.idle());
}

#[test]
fn cancel_after_release_rolls_back_and_before_does_not_touch_the_device() {
    let mut w = World::new(0);
    w.sides[0].instant = false;
    w.take(1, 1);
    w.deliver();
    let actions = w.sides[1].m.cancel(KB);
    assert_eq!(w.sides[1].m.cancel(KB), vec![]);
    w.apply(1, actions);
    w.deliver();
    assert_eq!(w.outcomes(1), vec![Outcome::Cancelled(Reason::Cancelled)]);
    w.finish_ops(0); // disconnect lands after the cancel
    w.finish_ops(0); // reconnect
    assert_eq!(w.outcomes(0), vec![Outcome::RolledBack]);
    assert!(w.on(0));

    let mut w = World::new(0);
    w.give(0, 2);
    let actions = w.sides[0].m.cancel(KB);
    w.apply(0, actions);
    w.deliver();
    assert_eq!(w.outcomes(0), vec![Outcome::Cancelled(Reason::Cancelled)]);
    assert!(w.sides[0].dev.calls().is_empty());
}

#[test]
fn push_without_ready_times_out() {
    let mut w = World::new(0);
    w.link_up = false;
    w.give(0, 1);
    w.advance(Timeouts::default().ready_ms);
    assert_eq!(w.outcomes(0), vec![Outcome::TimedOut]);
    assert!(w.sides[0].dev.calls().is_empty());
}

#[test]
fn a_second_local_handoff_of_the_same_device_is_busy() {
    let mut w = World::new(0);
    w.take(1, 1);
    assert_eq!(w.sides[1].m.take(HandoffId([2; 16]), KB, DeviceKind::Hid, 0), Err(Reason::Busy));
    assert_eq!(w.sides[1].m.give(HandoffId([2; 16]), KB, DeviceKind::Hid, 0), Err(Reason::Busy));
}

#[test]
fn a_request_during_a_running_handoff_is_busy() {
    let mut w = World::new(0);
    w.sides[0].instant = false;
    w.take(1, 1);
    w.deliver(); // releaser is now releasing (committed)
    let actions = w.sides[0].m.on_message(&Message::TakeRequest { id: HandoffId([9; 16]), address: KB, kind: DeviceKind::Hid }, 0);
    assert_eq!(actions, vec![Action::Send(Message::Refused { id: HandoffId([9; 16]), reason: Reason::Busy })]);
}

/// Both sides start at once: messages cross on the wire before either is
/// delivered. The lower peer id (side 0) must win, seen from both sides.
fn both_claim(first: impl Fn(&mut World), second: impl Fn(&mut World), holder: usize) -> World {
    let mut w = World::new(holder);
    first(&mut w);
    second(&mut w);
    w.deliver();
    w
}

#[test]
fn both_take_the_low_id_wins() {
    // Both want it; the holder is the high side, so low's request stands.
    let w = both_claim(|w| w.take(0, 1), |w| w.take(1, 2), 1);
    assert_eq!(w.outcomes(1), vec![Outcome::Conflict, Outcome::Moved]);
    assert_eq!(w.outcomes(0), vec![Outcome::Moved]);
    assert!(w.on(0) && !w.on(1) && w.idle());
    assert!(w.sent.iter().any(|(to, m)| *to == 1 && matches!(m, Message::Refused { reason: Reason::Conflict, .. })));
}

#[test]
fn both_take_when_the_winner_already_holds() {
    // Low wins but low holds it: high must release and the low request is
    // a no-op connect.
    let w = both_claim(|w| w.take(0, 1), |w| w.take(1, 2), 0);
    assert_eq!(w.outcomes(1)[0], Outcome::Conflict);
    assert_eq!(w.outcomes(1)[1], Outcome::Refused(Reason::NotHolder));
    assert_eq!(w.outcomes(0), vec![Outcome::Refused(Reason::NotHolder)]);
    assert!(w.on(0) && w.idle());
}

#[test]
fn both_take_in_the_other_order_gives_the_same_winner() {
    let w = both_claim(|w| w.take(1, 2), |w| w.take(0, 1), 1);
    assert_eq!(w.outcomes(1), vec![Outcome::Conflict, Outcome::Moved]);
    assert!(w.on(0));
}

#[test]
fn both_give_the_low_id_wins() {
    // Both claim to hold it (multipoint headphones): low's offer stands,
    // high becomes the taker.
    let mut w = World::new(0);
    w.sides[1].dev.connect(KB).unwrap();
    w.give(0, 1);
    w.give(1, 2);
    w.deliver();
    assert_eq!(w.outcomes(1), vec![Outcome::Conflict, Outcome::Moved]);
    assert_eq!(w.outcomes(0), vec![Outcome::Moved]);
    assert!(!w.on(0) && w.on(1) && w.idle());
}

#[test]
fn take_crossing_give_resolves_by_peer_id() {
    // High asks for it while low offers it: low's offer wins, high answers
    // Ready, the device moves to high.
    let w = both_claim(|w| w.give(0, 1), |w| w.take(1, 2), 0);
    assert_eq!(w.outcomes(1), vec![Outcome::Conflict, Outcome::Moved]);
    assert_eq!(w.outcomes(0), vec![Outcome::Moved]);
    assert!(w.on(1) && !w.on(0));

    // Low asks for it while high offers it: low's request wins, high
    // releases, the device moves to low.
    let w = both_claim(|w| w.take(0, 1), |w| w.give(1, 2), 1);
    assert_eq!(w.outcomes(1), vec![Outcome::Conflict, Outcome::Moved]);
    assert!(w.on(0) && !w.on(1));
}

#[test]
fn unknown_and_stale_messages_are_ignored() {
    let mut w = World::new(0);
    for m in [
        Message::Released { id: HandoffId([5; 16]) },
        Message::Taken { id: HandoffId([5; 16]) },
        Message::TakeFailed { id: HandoffId([5; 16]), reason: Reason::Timeout },
        Message::Ready { id: HandoffId([5; 16]) },
        Message::Cancel { id: HandoffId([5; 16]), reason: Reason::Timeout },
        Message::Ping { token: 1 },
    ] {
        assert!(w.sides[0].m.on_message(&m, 0).is_empty());
    }
    assert!(w.sides[0].m.on_device_result(HandoffId([5; 16]), DeviceOp::Connect, Ok(()), 0).is_empty());
    // A Taken that arrives before Released is ignored (wrong phase).
    w.take(1, 1);
    assert!(w.sides[1].m.on_message(&Message::Taken { id: HandoffId([1; 16]) }, 0).is_empty());
    assert!(w.on(0));
}

#[test]
fn next_deadline_tracks_the_earliest_wait() {
    let mut w = World::new(0);
    assert_eq!(w.sides[1].m.next_deadline(), None);
    w.now = 100;
    w.take(1, 1);
    assert_eq!(w.sides[1].m.next_deadline(), Some(100 + Timeouts::default().await_released_ms));
}
