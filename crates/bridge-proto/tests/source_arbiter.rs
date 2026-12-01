//! Port of `SourceArbiterTests.swift`.

use std::collections::BTreeSet;

use bridge_core::source_tag;
use bridge_proto::arbiter::{Admission, Effect, SourceArbiter, SourceGate, SourceGateMode};
use bridge_proto::control::{ControlMessage, SourceStatus};
use bridge_proto::quality::StreamQuality;

const ID_A: &str = "AAAAAAAA-0000-0000-0000-000000000001";
const ID_B: &str = "BBBBBBBB-0000-0000-0000-000000000002";

fn tag_a() -> u32 {
    source_tag(ID_A)
}

fn tag_b() -> u32 {
    source_tag(ID_B)
}

fn status(id: &str, name: &str, streaming: bool) -> SourceStatus {
    SourceStatus {
        source_id: id.to_owned(),
        name: name.to_owned(),
        source_tag: source_tag(id),
        driver_installed: true,
        output_is_ours: streaming,
        streaming_to_you: streaming,
        streaming_to: streaming.then(|| "iPhone".to_owned()),
        audio_playing: streaming,
        output_device_name: Some(if streaming { "iPhone (Mac Audio Bridge)" } else { "Speakers" }.to_owned()),
        volume: 1.0,
        muted: false,
        quality: StreamQuality::Opus192,
        used_by: None,
        problem: None,
        ..Default::default()
    }
}

fn send(to: &str, message: ControlMessage) -> Effect {
    Effect::send(to, message)
}

fn release(by_name: &str) -> ControlMessage {
    ControlMessage::Release { by_name: by_name.to_owned() }
}

fn adopt_any(excluding: &[u32]) -> SourceGateMode {
    SourceGateMode::AdoptAny { excluding: excluding.iter().copied().collect::<BTreeSet<u32>>() }
}

fn accept(new_stream: bool, adopted: bool) -> Admission {
    Admission::Accept { new_stream, adopted }
}

/// Two Macs, both browsed and control-connected, both idle.
fn two_macs() -> SourceArbiter {
    let mut arbiter = SourceArbiter::new();
    for (id, name) in [(ID_A, "Mac A"), (ID_B, "Mac B")] {
        arbiter.source_seen(id, name);
        arbiter.control_connected(id);
        let _ = arbiter.status_received(id, status(id, name, false));
    }
    arbiter
}

#[test]
fn connect_a_then_connect_b_releases_a_by_name_and_connects_b() {
    let mut arbiter = two_macs();
    assert_eq!(arbiter.gate_mode(), adopt_any(&[]));

    assert_eq!(arbiter.user_connect(ID_A), vec![send(ID_A, ControlMessage::Connect)]);
    assert_eq!(arbiter.active_id(), Some(ID_A));
    assert_eq!(arbiter.gate_mode(), SourceGateMode::Locked(tag_a()));
    assert!(arbiter.status_received(ID_A, status(ID_A, "Mac A", true)).is_empty());

    let effects = arbiter.user_connect(ID_B);
    assert_eq!(effects, vec![send(ID_A, release("Mac B")), send(ID_B, ControlMessage::Connect)]);
    assert_eq!(arbiter.active_id(), Some(ID_B));
    assert_eq!(arbiter.last_used_id(), Some(ID_B));
    assert_eq!(arbiter.gate_mode(), SourceGateMode::Locked(tag_b()));

    // A still reports streaming (the release is in flight): no second release.
    assert!(arbiter.status_received(ID_A, status(ID_A, "Mac A", true)).is_empty());
    // A stops; B starts; nothing else to do.
    assert!(arbiter.status_received(ID_A, status(ID_A, "Mac A", false)).is_empty());
    assert!(arbiter.status_received(ID_B, status(ID_B, "Mac B", true)).is_empty());
    assert_eq!(arbiter.active_id(), Some(ID_B));
}

#[test]
fn a_stale_not_streaming_status_right_after_connect_does_not_end_the_activation() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    assert!(arbiter.status_received(ID_A, status(ID_A, "Mac A", false)).is_empty());
    assert_eq!(arbiter.active_id(), Some(ID_A));
}

#[test]
fn mac_initiated_takeover_b_claims_while_a_streams_a_is_released() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", true));

    let effects = arbiter.claim_received(ID_B);
    assert_eq!(effects, vec![send(ID_A, release("Mac B"))]);
    assert_eq!(arbiter.active_id(), Some(ID_B));
    assert_eq!(arbiter.gate_mode(), SourceGateMode::Locked(tag_b()));

    // The newest explicit action wins: a tap on A takes it back.
    let back = arbiter.user_connect(ID_A);
    assert_eq!(back, vec![send(ID_B, release("Mac A")), send(ID_A, ControlMessage::Connect)]);
    assert_eq!(arbiter.active_id(), Some(ID_A));
}

#[test]
fn a_source_streaming_to_us_while_another_is_active_is_released_once_per_run() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let first = arbiter.status_received(ID_B, status(ID_B, "Mac B", true));
    assert_eq!(first, vec![send(ID_B, release("Mac A"))]);
    assert!(arbiter.status_received(ID_B, status(ID_B, "Mac B", true)).is_empty());
    assert_eq!(arbiter.active_id(), Some(ID_A));
    // After stopping and streaming again (without a claim): released again.
    let _ = arbiter.status_received(ID_B, status(ID_B, "Mac B", false));
    let again = arbiter.status_received(ID_B, status(ID_B, "Mac B", true));
    assert_eq!(again, vec![send(ID_B, release("Mac A"))]);
}

#[test]
fn with_nothing_active_a_mac_already_streaming_to_us_is_adopted() {
    let mut arbiter = SourceArbiter::new();
    arbiter.source_seen(ID_A, "Mac A");
    arbiter.control_connected(ID_A);
    let effects = arbiter.status_received(ID_A, status(ID_A, "Mac A", true));
    assert!(effects.is_empty());
    assert_eq!(arbiter.active_id(), Some(ID_A));
    assert_eq!(arbiter.last_used_id(), Some(ID_A));

    // A second Mac streaming at the same time is released.
    arbiter.source_seen(ID_B, "Mac B");
    arbiter.control_connected(ID_B);
    let second = arbiter.status_received(ID_B, status(ID_B, "Mac B", true));
    assert_eq!(second, vec![send(ID_B, release("Mac A"))]);
}

#[test]
fn disconnect_leaves_nothing_active_and_excludes_the_mac_until_it_claims() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", true));

    assert_eq!(arbiter.user_disconnect(ID_A), vec![send(ID_A, ControlMessage::Disconnect)]);
    assert_eq!(arbiter.active_id(), None);
    assert_eq!(arbiter.last_used_id(), Some(ID_A));
    assert_eq!(arbiter.gate_mode(), adopt_any(&[tag_a()]));
    // Its in-flight streaming status neither re-adopts it nor re-releases it.
    assert!(arbiter.status_received(ID_A, status(ID_A, "Mac A", true)).is_empty());
    assert_eq!(arbiter.active_id(), None);
    arbiter.audio_adopted(tag_a());
    assert_eq!(arbiter.active_id(), None);
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", false));

    // The Mac's user selects our output again: a claim brings it back.
    assert!(arbiter.claim_received(ID_A).is_empty());
    assert_eq!(arbiter.active_id(), Some(ID_A));
    assert_eq!(arbiter.gate_mode(), SourceGateMode::Locked(tag_a()));
}

#[test]
fn the_active_mac_stopping_on_its_own_leaves_nothing_active_and_reconnect_is_offered() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", true));
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", false));
    assert_eq!(arbiter.active_id(), None);
    assert_eq!(arbiter.gate_mode(), adopt_any(&[]));
    assert_eq!(arbiter.reconnect_last(), vec![send(ID_A, ControlMessage::Connect)]);
    assert_eq!(arbiter.active_id(), Some(ID_A));
}

#[test]
fn a_disappears_stays_listed_offline_as_last_used_and_reconnect_waits_for_it() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let _ = arbiter.status_received(ID_A, status(ID_A, "Mac A", true));

    arbiter.source_vanished(ID_A);
    assert_eq!(arbiter.active_id(), Some(ID_A)); // control connection still up
    arbiter.control_disconnected(ID_A);
    assert_eq!(arbiter.active_id(), None);
    assert_eq!(arbiter.last_used_id(), Some(ID_A));
    assert_eq!(arbiter.sources().get(ID_A).map(|s| s.is_online()), Some(false));
    assert_eq!(arbiter.sources().get(ID_A).map(|s| s.status.is_none()), Some(true));
    assert_eq!(arbiter.listed().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [ID_A, ID_B]);
    assert_eq!(arbiter.gate_mode(), adopt_any(&[]));
    assert!(arbiter.reconnect_last().is_empty()); // offline: nothing to send

    // Browsed again but the control connection is not up yet: still nothing.
    arbiter.source_seen(ID_A, "Mac A");
    assert!(arbiter.user_connect(ID_A).is_empty());
    assert_eq!(arbiter.active_id(), None);

    // B (not last used) going offline is dropped from the list.
    arbiter.source_vanished(ID_B);
    arbiter.control_disconnected(ID_B);
    assert!(!arbiter.sources().contains_key(ID_B));

    // The control connection comes up: one tap reconnects.
    arbiter.control_connected(ID_A);
    assert_eq!(arbiter.reconnect_last(), vec![send(ID_A, ControlMessage::Connect)]);
    assert_eq!(arbiter.active_id(), Some(ID_A));
}

#[test]
fn the_persisted_last_used_source_is_listed_before_discovery() {
    let mut arbiter = SourceArbiter::with_last_used(Some((ID_A, "Mac A")));
    assert_eq!(arbiter.listed().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Mac A"]);
    assert_eq!(arbiter.last_used().map(|s| s.is_online()), Some(false));
    assert!(arbiter.user_connect(ID_A).is_empty());
    arbiter.source_seen(ID_A, "Mac A");
    arbiter.control_connected(ID_A);
    assert_eq!(arbiter.reconnect_last(), vec![send(ID_A, ControlMessage::Connect)]);
}

#[test]
fn audio_adoption_known_streaming_mac_becomes_active_stale_does_not_unknown_locks_until_silent() {
    let mut arbiter = two_macs();
    // B's status says it is not streaming: a stray datagram does not adopt it.
    arbiter.audio_adopted(tag_b());
    assert_eq!(arbiter.active_id(), None);
    assert_eq!(arbiter.gate_mode(), adopt_any(&[]));

    // A Mac without a control connection (unknown tag).
    arbiter.audio_adopted(0x1234);
    assert_eq!(arbiter.gate_mode(), SourceGateMode::Locked(0x1234));
    arbiter.audio_stopped(0x1234);
    assert_eq!(arbiter.gate_mode(), adopt_any(&[]));

    // A Mac whose status has not arrived yet is adopted by its audio.
    arbiter.source_seen("C", "Mac C");
    arbiter.audio_adopted(source_tag("C"));
    assert_eq!(arbiter.active_id(), Some("C"));
}

#[test]
fn packets_from_a_non_active_source_are_dropped_switching_resets_once_on_a_primary() {
    let mut arbiter = two_macs();
    let _ = arbiter.user_connect(ID_A);
    let mut gate = SourceGate::default();
    gate.set_mode(arbiter.gate_mode());

    assert_eq!(gate.admit(tag_a(), true), accept(true, false));
    assert_eq!(gate.admit(tag_a(), true), accept(false, false));
    assert_eq!(gate.admit(tag_b(), true), Admission::Drop);
    assert_eq!(gate.admit(0, true), Admission::Drop);

    let _ = arbiter.claim_received(ID_B);
    gate.set_mode(arbiter.gate_mode());
    // Both Macs stream for a moment: A is dropped from now on.
    assert_eq!(gate.admit(tag_a(), true), Admission::Drop);
    // B's first datagram without a primary cannot start the new stream.
    assert_eq!(gate.admit(tag_b(), false), Admission::Drop);
    assert_eq!(gate.admit(tag_b(), true), accept(true, false));
    assert_eq!(gate.admit(tag_b(), false), accept(false, false));
    assert_eq!(gate.admit(tag_a(), true), Admission::Drop);
}

#[test]
fn the_gate_adopts_the_first_non_excluded_stream_and_locks_onto_it() {
    let mut gate = SourceGate::new(adopt_any(&[tag_a()]));
    assert_eq!(gate.admit(tag_a(), true), Admission::Drop);
    assert_eq!(gate.admit(tag_b(), true), accept(true, true));
    assert_eq!(gate.mode(), &SourceGateMode::Locked(tag_b()));
    assert_eq!(gate.admit(0x99, true), Admission::Drop);
    // Reopened while B keeps streaming: B continues without a reset.
    gate.set_mode(adopt_any(&[]));
    assert_eq!(gate.admit(tag_b(), false), accept(false, true));
}
