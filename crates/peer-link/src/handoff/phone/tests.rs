//! The phone handoff machine on a virtual clock, with device calls answered
//! by hand.

use super::*;
use crate::device::DeviceIds;
use crate::message::Message;
use crate::store::PairingKey;

const HP: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
const RELEASE_MS: u64 = 8_000;
const RECLAIM_MS: u64 = 15_000;

fn id(n: u8) -> HandoffId {
    HandoffId([n; 16])
}

fn machine(hold_off_ms: u64, poll_ms: u64) -> PhoneHandoff {
    let timeouts = Timeouts { release_ms: RELEASE_MS, reclaim_ms: RECLAIM_MS, ..Timeouts::default() };
    PhoneHandoff::new(DeviceIds::new(&PairingKey([7; 32])), timeouts, Timings { hold_off_ms, poll_ms })
}

/// What the peer is told, in order.
fn told(actions: &[Action]) -> Vec<(DeviceEvent, Option<Reason>)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Send(Message::DeviceEvent { event, reason, .. }) => Some((*event, *reason)),
            _ => None,
        })
        .collect()
}

/// The device calls asked for, in order.
fn calls(actions: &[Action]) -> Vec<DeviceOp> {
    actions.iter().filter_map(|a| match a {
        Action::Device { op, .. } => Some(*op),
        _ => None,
    }).collect()
}

/// How requests ended, in order.
fn endings(actions: &[Action]) -> Vec<(Request, Outcome)> {
    actions.iter().filter_map(|a| match a {
        Action::Finished { request, outcome, .. } => Some((*request, *outcome)),
        _ => None,
    }).collect()
}

/// Releases `HP` and lets the disconnect succeed at `now`.
fn released(m: &mut PhoneHandoff, id: HandoffId, now: u64) -> Vec<Action> {
    assert_eq!(calls(&m.release(id, HP, now)), vec![DeviceOp::Disconnect]);
    let actions = m.on_device_result(id, HP, DeviceOp::Disconnect, Ok(()), now);
    assert_eq!(told(&actions), vec![(DeviceEvent::Released, None)]);
    actions
}

#[test]
fn the_peer_is_told_by_opaque_id() {
    let ids = DeviceIds::new(&PairingKey([7; 32]));
    let mut m = machine(30_000, 500);
    let actions = m.release(id(1), HP, 0);
    assert_eq!(calls(&actions), vec![DeviceOp::Disconnect]);
    // A refusal is a message with the same device id, so the peer can
    // match it to its request.
    let again = m.release(id(2), HP, 1);
    assert_eq!(
        again,
        vec![
            Action::Send(Message::DeviceEvent { id: id(2), device: ids.id(HP), event: DeviceEvent::Failed, reason: Some(Reason::Busy) }),
            Action::Finished { id: id(2), address: HP, request: Request::Release, outcome: Outcome::Failed(Reason::Busy) }
        ]
    );
    let shown = ids.id(HP).to_string();
    assert_eq!(shown.len(), 32);
    assert!(!shown.contains(':'), "the address stays here: {shown}");
}

#[test]
fn release_then_the_peer_has_it() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    assert!(m.is_held_off(HP) && !m.is_busy(HP));
    assert_eq!(endings(&m.report(id(1), true, 1_000)), vec![(Request::Release, Outcome::MovedToPeer)]);
    assert!(m.is_idle(), "the hold-off ends with the report");
}

#[test]
fn a_device_that_comes_back_is_disconnected_again() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    // Nothing to read before the first poll is due.
    let mut due: Vec<DeviceAddress> = m.polls_due(400).collect();
    assert!(due.is_empty());
    due = m.polls_due(500).collect();
    assert_eq!(due, vec![HP]);
    // Connected here again: disconnect it, tell the peer.
    assert_eq!(calls(&m.observed(HP, true, 500)), vec![DeviceOp::Disconnect]);
    assert!(m.is_busy(HP));
    // While that runs, a poll changes nothing.
    due = m.polls_due(600).collect();
    assert!(due.is_empty());
    assert!(m.observed(HP, true, 600).is_empty());
    assert_eq!(told(&m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 700)), vec![(DeviceEvent::KeptAway, None)]);
    // Not connected at the next poll: nothing.
    assert!(m.observed(HP, false, 1_200).is_empty());
    // The window runs from the last disconnect; then it ends.
    assert!(m.tick(700 + 29_999).is_empty());
    let end = m.tick(700 + 30_000);
    assert_eq!(told(&end), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert_eq!(endings(&end), vec![(Request::Release, Outcome::Released)]);
    assert!(m.is_idle());
}

#[test]
fn a_disconnected_again_device_counts_as_not_connected() {
    // It left by itself between the poll and the call.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    let actions = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), 600);
    assert_eq!(told(&actions), vec![(DeviceEvent::KeptAway, None)]);
}

#[test]
fn the_window_restarts_with_every_return_but_not_past_the_hard_limit() {
    let mut m = machine(1_000, 100);
    released(&mut m, id(1), 0);
    for at in [900_u64, 1_850, 2_800, 3_750] {
        assert_eq!(calls(&m.observed(HP, true, at)), vec![DeviceOp::Disconnect]);
        assert_eq!(told(&m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), at + 5)), vec![(DeviceEvent::KeptAway, None)]);
    }
    assert!(m.is_held_off(HP), "the window restarted: 3_755 + 1_000, capped at 4_000");
    // The fourth return is near the cap: the window ends at 4_000 whatever comes.
    assert_eq!(calls(&m.observed(HP, true, 3_950)), vec![DeviceOp::Disconnect]);
    assert_eq!(told(&m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 3_960)), vec![(DeviceEvent::KeptAway, None)]);
    assert!(m.tick(3_999).is_empty());
    let end = m.tick(4_000);
    assert_eq!(told(&end), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert!(m.is_idle());
    // A return after the cap ends the hold-off at once.
    let mut m = machine(1_000, 100);
    released(&mut m, id(1), 0);
    for at in [900_u64, 1_850, 2_800, 3_750] {
        m.observed(HP, true, at);
        m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), at + 5);
    }
    m.observed(HP, true, 3_999);
    let end = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 4_001);
    assert_eq!(told(&end), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert!(m.is_idle());
}

#[test]
fn a_hanging_disconnect_times_out_and_a_late_success_puts_the_device_back() {
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    assert!(m.tick(RELEASE_MS - 1).is_empty());
    let out = m.tick(RELEASE_MS);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::Timeout))]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::Timeout))]);
    // The call is still running: it blocks, though it was reported as over.
    assert!(m.is_busy(HP) && !m.is_held_off(HP));
    assert!(m.abandoned(id(1)), "and its late result is still expected");
    assert_eq!(told(&m.connect(id(2), HP, RELEASE_MS + 1)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    // The disconnect lands after all: reconnect, as far as the peer knows it failed.
    assert_eq!(calls(&m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 9_000)), vec![DeviceOp::Connect]);
    let back = m.on_device_result(id(1), HP, DeviceOp::Connect, Ok(()), 9_500);
    assert_eq!(told(&back), vec![(DeviceEvent::BackOnMac, None)]);
    assert_eq!(endings(&back), vec![(Request::Release, Outcome::BackHere)]);
    assert!(m.is_idle() && !m.abandoned(id(1)));

    // Unless the peer reports it has the device meanwhile.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    m.tick(RELEASE_MS);
    assert!(m.report(id(1), true, 8_500).is_empty());
    let late = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 9_000);
    assert!(calls(&late).is_empty());
    assert_eq!(endings(&late), vec![(Request::Release, Outcome::MovedToPeer)]);
    assert!(m.is_idle());
}

#[test]
fn a_late_failure_after_a_timeout_changes_nothing() {
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    m.tick(RELEASE_MS);
    assert!(m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::Os(-1)), 9_000).is_empty());
    assert!(m.is_idle());
}

#[test]
fn release_fails_when_the_device_is_not_here_or_the_call_fails() {
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), 10);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::NotHolder))]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::NotHolder))]);
    assert!(m.is_idle());

    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::Os(-1)), 10);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::DeviceError))]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::DeviceError))]);
}

#[test]
fn a_give_up_report_rolls_back() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    assert_eq!(calls(&m.report(id(1), false, 2_000)), vec![DeviceOp::Connect]);
    assert!(!m.is_held_off(HP) && m.is_busy(HP));
    let back = m.on_device_result(id(1), HP, DeviceOp::Connect, Ok(()), 2_400);
    assert_eq!(told(&back), vec![(DeviceEvent::BackOnMac, None)]);
    assert_eq!(endings(&back), vec![(Request::Release, Outcome::BackHere)]);
    assert!(m.is_idle());

    // The reconnect fails: the device may be nowhere.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.report(id(1), false, 2_000);
    let lost = m.on_device_result(id(1), HP, DeviceOp::Connect, Err(DeviceError::Os(-1)), 2_400);
    assert_eq!(told(&lost), vec![(DeviceEvent::Nowhere, None)]);
    assert_eq!(endings(&lost), vec![(Request::Release, Outcome::Nowhere)]);

    // A late failure after the deadline was already reported: nothing twice.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.report(id(1), false, 2_000);
    let out = m.tick(2_000 + RECLAIM_MS);
    assert_eq!(told(&out), vec![(DeviceEvent::Nowhere, None)]);
    assert!(m.on_device_result(id(1), HP, DeviceOp::Connect, Err(DeviceError::Os(-1)), 20_000).is_empty());
    assert!(m.is_idle());

    // The reconnect hangs: reported as nowhere, corrected if it lands.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.report(id(1), false, 2_000);
    let out = m.tick(2_000 + RECLAIM_MS);
    assert_eq!(told(&out), vec![(DeviceEvent::Nowhere, None)]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Nowhere)]);
    let late = m.on_device_result(id(1), HP, DeviceOp::Connect, Ok(()), 20_000);
    assert_eq!(told(&late), vec![(DeviceEvent::BackOnMac, None)]);
    assert_eq!(endings(&late), vec![(Request::Release, Outcome::BackHere)]);
}

#[test]
fn a_report_during_a_return_disconnect_is_acted_on_afterwards() {
    // "I have them" while the device is being disconnected here again.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    assert!(m.report(id(1), true, 550).is_empty());
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 600);
    assert_eq!(told(&out), vec![(DeviceEvent::KeptAway, None)]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::MovedToPeer)]);
    assert!(m.is_idle());

    // "I gave up" in the same moment: reconnect once it is away.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    m.report(id(1), false, 550);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 600);
    assert_eq!(told(&out), vec![(DeviceEvent::KeptAway, None)]);
    assert_eq!(calls(&out), vec![DeviceOp::Connect]);
}

#[test]
fn a_hanging_return_disconnect_ends_the_request() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    let out = m.tick(500 + RELEASE_MS);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::Timeout))]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::Timeout))]);
    assert!(!m.is_held_off(HP));
    // Whatever the call does later is not reported again.
    assert!(m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 9_000).is_empty());
    assert!(m.is_idle());

    // A re-disconnect that fails is told as a device error.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::Os(-1)), 600);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::DeviceError))]);
    assert!(m.is_idle());
}

#[test]
fn a_rollback_resumed_on_another_session_connects_and_reports() {
    let mut m = machine(30_000, 500);
    assert_eq!(calls(&m.resume_rollback(id(9), HP, 0)), vec![DeviceOp::Connect]);
    assert!(m.is_busy(HP));
    // While it runs, nothing else can start on the device.
    assert_eq!(told(&m.connect(id(3), HP, 1)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    let back = m.on_device_result(id(9), HP, DeviceOp::Connect, Ok(()), 300);
    assert_eq!(told(&back), vec![(DeviceEvent::BackOnMac, None)]);
    assert_eq!(endings(&back), vec![(Request::Release, Outcome::BackHere)]);
    assert!(m.is_idle());
    // A device this session already works on is left alone.
    let mut m = machine(30_000, 500);
    m.connect(id(4), HP, 0);
    assert!(m.resume_rollback(id(9), HP, 1).is_empty());
}

#[test]
fn take_back_connects_the_device_here() {
    let mut m = machine(30_000, 500);
    assert_eq!(calls(&m.connect(id(2), HP, 0)), vec![DeviceOp::Connect]);
    let ok = m.on_device_result(id(2), HP, DeviceOp::Connect, Ok(()), 300);
    assert_eq!(told(&ok), vec![(DeviceEvent::Connected, None)]);
    assert_eq!(endings(&ok), vec![(Request::Connect, Outcome::BackHere)]);
    assert!(m.is_idle());

    // Not paired, refused by the device, or not known.
    for (error, reason) in [(DeviceError::NotPaired, Reason::NotPaired), (DeviceError::Os(-1), Reason::DeviceError), (DeviceError::Unknown, Reason::UnknownDevice)] {
        let mut m = machine(30_000, 500);
        m.connect(id(2), HP, 0);
        let out = m.on_device_result(id(2), HP, DeviceOp::Connect, Err(error), 300);
        assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(reason))]);
        assert_eq!(endings(&out), vec![(Request::Connect, Outcome::Failed(reason))]);
        assert!(m.is_idle());
    }

    // It hangs: timed out, corrected if it lands after all.
    let mut m = machine(30_000, 500);
    m.connect(id(2), HP, 0);
    let out = m.tick(m.timeouts.acquire_ms);
    assert_eq!(told(&out), vec![(DeviceEvent::Failed, Some(Reason::Timeout))]);
    let late = m.on_device_result(id(2), HP, DeviceOp::Connect, Ok(()), 20_000);
    assert_eq!(told(&late), vec![(DeviceEvent::Connected, None)]);
    assert_eq!(endings(&late), vec![(Request::Connect, Outcome::BackHere)]);
    assert!(m.is_idle());
}

#[test]
fn take_back_ends_a_hold_off() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    let out = m.connect(id(2), HP, 1_000);
    assert_eq!(told(&out), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Interrupted)]);
    assert_eq!(calls(&out), vec![DeviceOp::Connect]);
    assert!(!m.is_held_off(HP));
    let ok = m.on_device_result(id(2), HP, DeviceOp::Connect, Ok(()), 1_100);
    assert_eq!(endings(&ok), vec![(Request::Connect, Outcome::BackHere)]);
}

#[test]
fn one_request_per_device() {
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    assert_eq!(told(&m.release(id(2), HP, 1)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    assert_eq!(told(&m.connect(id(3), HP, 1)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 2);
    assert!(m.is_held_off(HP));
    assert_eq!(told(&m.release(id(4), HP, 3)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    // A take-back may replace the hold-off.
    assert_eq!(calls(&m.connect(id(5), HP, 4)), vec![DeviceOp::Connect]);
    assert_eq!(told(&m.connect(id(6), HP, 5)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    assert_eq!(told(&m.release(id(7), HP, 5)), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);

    // Another device is not affected.
    let other = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x03]);
    assert_eq!(calls(&m.connect(id(8), other, 5)), vec![DeviceOp::Connect]);
}

#[test]
fn reports_for_other_requests_are_ignored() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.connect(id(2), DeviceAddress([9; 6]), 1);
    assert!(m.report(id(9), false, 10).is_empty());
    assert!(m.report(id(2), false, 10).is_empty(), "a take-back has no release to give up");
    assert!(m.is_held_off(HP) && m.is_busy(DeviceAddress([9; 6])));
    assert_eq!(m.address_of(id(1)), Some(HP));
    assert_eq!(m.address_of(id(9)), None);
}

#[test]
fn another_handoff_or_session_ends_a_hold_off() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    let out = m.cancel(HP);
    assert_eq!(told(&out), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Interrupted)]);
    assert!(m.is_idle() && m.cancel(HP).is_empty());

    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    let ended = m.supersede(HP);
    assert_eq!(told(&ended), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert_eq!(endings(&ended), vec![(Request::Release, Outcome::Interrupted)]);
    assert!(m.is_idle());
    // While a call runs, the call is left alone and only the hold-off goes.
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.observed(HP, true, 500);
    assert!(m.cancel(HP).is_empty());
    let ended = m.supersede(HP);
    assert_eq!(told(&ended), vec![(DeviceEvent::HoldOffEnded, None)]);
    assert_eq!(endings(&ended), vec![(Request::Release, Outcome::Interrupted)]);
    assert!(m.is_busy(HP) && !m.is_held_off(HP));
    assert!(m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 600).is_empty());
    assert!(m.is_idle());
}
#[test]
fn a_machine_refusal_ends_the_refused_request() {
    // While the first disconnect runs, a second request under a new id
    // for the same device is refused on this session, which owns the
    // claim: the refusal must end the second request, or its record on
    // this computer would run forever.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    let refused = m.release(id(2), HP, 1);
    assert_eq!(told(&refused), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    assert_eq!(endings(&refused), vec![(Request::Release, Outcome::Failed(Reason::Busy))]);
    assert!(calls(&refused).is_empty());
    assert_eq!(endings(&m.connect(id(3), HP, 2)), vec![(Request::Connect, Outcome::Failed(Reason::Busy))]);
    assert!(m.address_of(id(2)).is_none() && m.address_of(id(3)).is_none(), "nothing was started for them");
    // The first request runs on.
    assert_eq!(told(&m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 3)), vec![(DeviceEvent::Released, None)]);
}

#[test]
fn a_pending_call_is_reported_only_while_its_request_stands() {
    let mut m = machine(30_000, 500);
    assert!(m.pending(id(1)).is_none());
    m.release(id(1), HP, 0);
    assert_eq!(m.pending(id(1)), Some(Pending { address: HP, op: DeviceOp::Disconnect, deadline: RELEASE_MS, abandoned: false }));
    let actions = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 0);
    assert_eq!(told(&actions), vec![(DeviceEvent::Released, None)]);
    assert!(m.pending(id(1)).is_none(), "the hold-off waits for no call");
    m.observed(HP, true, 500);
    // The re-keep belongs to the hold-off: it stands while the hold-off does.
    let rekeep = Pending { address: HP, op: DeviceOp::Disconnect, deadline: 500 + RELEASE_MS, abandoned: false };
    assert_eq!(m.pending(id(1)), Some(rekeep));
    // Another request ended the hold-off meanwhile: the re-keep may still
    // be running, but it is no longer a call to start.
    let ended = m.supersede(HP);
    assert_eq!(endings(&ended), vec![(Request::Release, Outcome::Interrupted)]);
    assert!(m.is_busy(HP), "the call itself is still outstanding");
    assert!(m.pending(id(1)).is_none(), "and must not be started now");
    // A late result of it just ends the entry.
    assert!(m.on_device_result(id(1), HP, DeviceOp::Disconnect, Ok(()), 600).is_empty());
    assert!(m.is_idle());
}

#[test]
fn a_failed_disconnect_counts_as_moved_when_the_peer_has_the_device() {
    // The headphones left for the phone by themselves, and the phone said
    // so while the Mac was still trying to disconnect them.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    assert!(m.report(id(1), true, 100).is_empty());
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), 200);
    assert!(told(&out).is_empty(), "the peer knows it has them");
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::MovedToPeer)]);
    assert!(m.is_idle());
    // Without the report it is what it is: the device was not here.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), 200);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::NotHolder))]);
    // A real error is still a failure, report or not.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    m.report(id(1), true, 100);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::Os(-1)), 200);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::Failed(Reason::DeviceError))]);
    // After a timeout the correction still counts.
    let mut m = machine(30_000, 500);
    m.release(id(1), HP, 0);
    m.tick(RELEASE_MS);
    m.report(id(1), true, RELEASE_MS + 1);
    let out = m.on_device_result(id(1), HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), RELEASE_MS + 2);
    assert_eq!(endings(&out), vec![(Request::Release, Outcome::MovedToPeer)]);
}

#[test]
fn a_request_id_is_used_once() {
    let mut m = machine(30_000, 500);
    released(&mut m, id(1), 0);
    m.report(id(1), true, 100);
    assert!(m.is_done(id(1)) && !m.is_done(id(2)));
    // The same id again, for another release: refused, and nothing runs.
    let again = m.release(id(1), HP, 200);
    assert_eq!(told(&again), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    assert_eq!(endings(&again), vec![(Request::Release, Outcome::Failed(Reason::Busy))]);
    assert!(calls(&again).is_empty() && m.is_idle(), "no second disconnect for an id that is over");
    // Also for a take-back, and for a rollback resumed on another session.
    assert_eq!(endings(&m.connect(id(1), HP, 201)), vec![(Request::Connect, Outcome::Failed(Reason::Busy))]);
    assert!(m.resume_rollback(id(1), HP, 202).is_empty());
    assert!(m.is_idle());
    // A refused id counts as used as well.
    m.release(id(5), HP, 300);
    let refused = m.release(id(6), HP, 301);
    assert_eq!(endings(&refused), vec![(Request::Release, Outcome::Failed(Reason::Busy))]);
    assert!(m.is_done(id(6)));
    m.on_device_result(id(5), HP, DeviceOp::Disconnect, Ok(()), 302);
    let again = m.release(id(6), HP, 303);
    assert_eq!(told(&again), vec![(DeviceEvent::Failed, Some(Reason::Busy))]);
    assert!(calls(&again).is_empty());
}

#[test]
fn remembered_ids_are_bounded() {
    let mut m = machine(30_000, 500);
    let mut n = 0u8;
    for _ in 0..REMEMBERED_REQUESTS + 5 {
        let request = HandoffId([n; 16]);
        n += 1;
        m.release(request, HP, 0);
        let out = m.on_device_result(request, HP, DeviceOp::Disconnect, Err(DeviceError::NotConnected), 0);
        assert_eq!(endings(&out).len(), 1);
    }
    assert!(!m.is_done(HandoffId([0; 16])), "the oldest ids are forgotten");
    assert!(m.is_done(HandoffId([n - 1; 16])));
}
