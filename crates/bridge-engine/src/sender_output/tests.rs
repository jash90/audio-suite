//! The controller with an output port over [`FakeOutputSystem`]: the
//! Swift sender's automatic mode and volume keys, without Core Audio.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use bridge_proto::control::{ControlMessage, PhoneHello, SourceStatus};
use bridge_proto::quality::StreamQuality;
use bridge_proto::selection::ReceiverTarget;

use super::*;
use crate::sender_control::{LocalCommand, SenderCommand, SenderController, SenderIdentity, SessionId};

fn airpods() -> OutputDeviceInfo {
    OutputDeviceInfo::new("AA-BB-CC:output", "AirPods", false)
}

fn controller() -> SenderController {
    SenderController::new(
        SenderIdentity { source_id: "SRC-1".into(), name: "Desk".into(), output_device_name: Some("capture".into()) },
        None,
        StreamQuality::Opus96,
        0.0,
    )
}

fn peer() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 50_000))
}

fn statuses(commands: &[SenderCommand]) -> Vec<(SessionId, SourceStatus)> {
    commands
        .iter()
        .filter_map(|c| match c {
            SenderCommand::Send(id, ControlMessage::Status(s)) => Some((*id, s.clone())),
            _ => None,
        })
        .collect()
}

fn claims(commands: &[SenderCommand]) -> Vec<SessionId> {
    commands
        .iter()
        .filter_map(|c| match c {
            SenderCommand::Send(id, ControlMessage::Claim) => Some(*id),
            _ => None,
        })
        .collect()
}

fn service(name: &str) -> ReceiverTarget {
    ReceiverTarget::Service(name.into())
}

/// A follow-mode controller with phone P1 (receiver "iPhone A", visible)
/// said hello on session 1.
fn follow(outputs: FakeOutputs, remembered: Option<OutputDeviceInfo>) -> (SenderController, FakeOutputSystem) {
    let fake = FakeOutputSystem::new(outputs);
    let mut c = controller();
    c.attach_output(OutputLink { system: Box::new(fake.clone()), follow_default: true, remembered }, 0.0);
    c.session_opened(1, peer());
    c.handle(1, ControlMessage::Hello(PhoneHello::new("P1", "Phone 1", "iPhone A")), 0.0);
    c.receivers_changed(&["iPhone A".into()], 0.0);
    (c, fake)
}

#[test]
fn nothing_streams_until_the_bridge_is_the_default_output() {
    let (mut c, fake) = follow(FakeOutputs::with_speakers(), None);
    assert_eq!(c.stream_target(), None, "a receiver is visible but the Mac plays on its speakers");
    let s = statuses(&c.tick(3.0));
    assert!(!s[0].1.output_is_ours);
    assert!(s[0].1.driver_installed);
    assert_eq!(s[0].1.problem, None, "no 'cannot see the receiver' while the output is elsewhere");
    assert_eq!(s[0].1.output_device_name.as_deref(), Some("MacBook Pro Speakers"));
    assert!(fake.state().default_sets.is_empty(), "nothing switched on its own");
}

/// Swift `handleOutputTransition(.becameOurs)` + `sendPendingClaim`.
#[test]
fn selecting_the_bridge_on_the_mac_streams_and_claims_the_phone() {
    let (mut c, fake) = follow(FakeOutputs::with_speakers(), None);
    fake.state().select(BRIDGE_OUTPUT_UID);
    assert!(c.take_output_changes());
    let commands = c.output_changed(1.0);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert_eq!(claims(&commands), vec![1], "the claim goes before the status reporting the stream");
    let first_claim = commands.iter().position(|c| matches!(c, SenderCommand::Send(_, ControlMessage::Claim)));
    let first_status = commands.iter().position(|c| matches!(c, SenderCommand::Send(_, ControlMessage::Status(_))));
    assert!(first_claim < first_status);
    assert!(statuses(&commands)[0].1.output_is_ours);
    assert!(claims(&c.tick(2.0)).is_empty(), "sent once");
    assert_eq!(c.output_state().unwrap().remembered, Some(FakeOutputs::speakers()));
}

/// Swift `OutputRestoreModel`: the first observation is not a transition.
#[test]
fn a_bridge_already_selected_at_launch_streams_without_a_claim() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.default_uid = Some(BRIDGE_OUTPUT_UID.into());
    let fake = FakeOutputSystem::new(outputs);
    let mut c = controller();
    c.attach_output(OutputLink { system: Box::new(fake.clone()), follow_default: true, remembered: None }, 0.0);
    c.session_opened(1, peer());
    let commands = c.handle(1, ControlMessage::Hello(PhoneHello::new("P1", "Phone 1", "iPhone A")), 0.0);
    assert!(claims(&commands).is_empty());
    let commands = c.receivers_changed(&["iPhone A".into()], 0.1);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert!(claims(&commands).is_empty(), "launching is not an explicit action");
}

/// Swift `phoneConnect`: remember, switch, no claim back for 2 s.
#[test]
fn a_phone_connect_switches_the_output_to_the_bridge_without_a_claim() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices.push(airpods());
    outputs.default_uid = Some(airpods().uid);
    let (mut c, fake) = follow(outputs, None);
    let commands = c.handle(1, ControlMessage::Connect, 1.0);
    assert_eq!(fake.state().default_sets, vec![BRIDGE_OUTPUT_UID.to_owned()]);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert!(claims(&commands).is_empty(), "the phone asked for it");
    assert!(statuses(&commands)[0].1.streaming_to_you);
    assert_eq!(c.output_state().unwrap().remembered, Some(airpods()));
    assert!(claims(&c.tick(1.5)).is_empty());
    // A second Connect while the bridge is the output switches nothing.
    c.handle(1, ControlMessage::Connect, 4.0);
    assert_eq!(fake.state().default_sets.len(), 1);
}

/// Swift `phoneRelease` with a previous output: switch back, which stops
/// the stream in the same pass.
#[test]
fn a_disconnect_switches_back_and_stops_in_the_same_pass() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices.push(airpods());
    outputs.default_uid = Some(airpods().uid);
    let (mut c, fake) = follow(outputs, None);
    c.handle(1, ControlMessage::Connect, 1.0);
    // Core Audio's read-back may lag behind the switch.
    fake.state().lag_switches = true;
    let s = statuses(&c.handle(1, ControlMessage::Disconnect, 5.0));
    assert_eq!(fake.state().default_sets.last().map(String::as_str), Some(airpods().uid.as_str()));
    assert_eq!(c.stream_target(), None);
    assert!(!s[0].1.streaming_to_you, "the reply already says it stopped");
    assert!(!s[0].1.output_is_ours);
    assert!(!c.is_released(), "the output moved: no pause to resume");
    // Still stopped while the read-back catches up, and after.
    c.tick(5.5);
    assert_eq!(c.stream_target(), None);
    fake.state().settle();
    c.tick(6.0);
    assert_eq!(c.stream_target(), None);
    assert!(claims(&c.tick(7.0)).is_empty());
}

/// Swift `phoneRelease` with nowhere to go: keep the output, pause
/// (`releasedHold`), "used by"; `resumeAfterRelease` claims the phone back.
#[test]
fn a_release_with_no_other_output_pauses_until_resume() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices = vec![FakeOutputs::bridge()];
    outputs.default_uid = Some(BRIDGE_OUTPUT_UID.into());
    let (mut c, fake) = follow(outputs, None);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    let s = statuses(&c.handle(1, ControlMessage::Release { by_name: "Studio".into() }, 1.0));
    assert!(fake.state().default_sets.is_empty(), "nothing to switch to");
    assert_eq!(c.stream_target(), None);
    assert!(c.is_released());
    assert_eq!(c.used_by(), Some("Studio"));
    assert_eq!(s[0].1.used_by.as_deref(), Some("Studio"));
    assert!(s[0].1.output_is_ours);
    c.tick(3.0);
    assert_eq!(c.stream_target(), None, "still paused");
    let commands = c.resume_after_release(4.0);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert_eq!(claims(&commands), vec![1]);
    assert_eq!(c.used_by(), None);
}

/// Swift `handleOutputTransition(.leftOurs)`.
#[test]
fn leaving_the_bridge_stops_and_clears_the_pause_and_the_claim() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices = vec![FakeOutputs::bridge()];
    outputs.default_uid = Some(BRIDGE_OUTPUT_UID.into());
    let (mut c, fake) = follow(outputs, None);
    c.handle(1, ControlMessage::Release { by_name: "Studio".into() }, 1.0);
    assert!(c.is_released());
    // Headphones plugged in and picked: the pause ends with the output.
    fake.state().devices.push(airpods());
    fake.state().select(&airpods().uid);
    c.output_changed(2.0);
    assert!(!c.is_released());
    assert_eq!(c.stream_target(), None);
    // A Mac-side switch back to the bridge streams and claims again.
    fake.state().select(BRIDGE_OUTPUT_UID);
    let commands = c.output_changed(3.0);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert_eq!(claims(&commands), vec![1]);
}

/// "Use iPhone as output" / "Switch back to …".
#[test]
fn the_menu_switches_the_output_and_back_to_the_remembered_one() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices.push(airpods());
    // Remembered from the last launch, the speakers are the default now.
    let (mut c, fake) = follow(outputs, Some(airpods()));
    assert_eq!(c.output_state().unwrap().remembered, Some(FakeOutputs::speakers()), "the current output wins");
    let commands = c.use_bridge_output(1.0);
    assert_eq!(fake.state().default_uid.as_deref(), Some(BRIDGE_OUTPUT_UID));
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert_eq!(claims(&commands), vec![1], "an explicit action on the Mac");
    c.switch_back_output(2.0);
    assert_eq!(fake.state().default_uid, Some(FakeOutputs::speakers().uid));
    assert_eq!(c.stream_target(), None);
    // The remembered device is gone: built-in, then any other output.
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices = vec![airpods(), FakeOutputs::bridge(), FakeOutputs::speakers()];
    outputs.default_uid = Some(BRIDGE_OUTPUT_UID.into());
    let display = OutputDeviceInfo::new("Display:1", "LG UltraFine", false);
    let (mut c, fake) = follow(outputs, Some(display));
    fake.state().devices.retain(|d| d.uid != airpods().uid);
    c.switch_back_output(1.0);
    assert_eq!(fake.state().default_uid, Some(FakeOutputs::speakers().uid));
}

#[test]
fn a_failed_switch_is_reported_to_the_phone() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.refuse_switch = true;
    let (mut c, _fake) = follow(outputs, None);
    let s = statuses(&c.handle(1, ControlMessage::Connect, 1.0));
    assert_eq!(c.stream_target(), None);
    assert_eq!(s[0].1.problem.as_deref(), Some(SWITCH_FAILED));
}

#[test]
fn without_the_driver_nothing_streams_and_the_phone_is_told() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.devices.retain(|d| d.uid != BRIDGE_OUTPUT_UID);
    let (mut c, fake) = follow(outputs, None);
    c.handle(1, ControlMessage::Connect, 1.0);
    let s = statuses(&c.tick(3.0));
    assert_eq!(c.stream_target(), None);
    assert!(!s[0].1.driver_installed);
    assert!(!s[0].1.output_is_ours);
    assert_eq!(s[0].1.problem.as_deref(), Some(DRIVER_MISSING));
    assert!(fake.state().default_sets.is_empty());
    // Installed while running (coreaudiod restarts): picked up on the
    // next pass.
    fake.state().devices.push(FakeOutputs::bridge());
    fake.state().select(BRIDGE_OUTPUT_UID);
    c.output_changed(2.0);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
}

/// Swift `updateVolume` and the phone's `setVolume` / `setMuted`
/// (`BridgeDevice.setVolumeScalar` / `setMuted`, then read back).
#[test]
fn the_bridge_volume_and_mute_are_the_gain_in_both_directions() {
    let mut outputs = FakeOutputs::with_speakers();
    outputs.default_uid = Some(BRIDGE_OUTPUT_UID.into());
    let (mut c, fake) = follow(outputs, None);
    assert_eq!(c.gain(), 0.5, "the device's volume, not 1.0");
    c.set_local_volume(1.0);
    assert_eq!(c.gain(), 0.5, "a start volume never overrides the device");
    // The phone's slider writes the device.
    let s = statuses(&c.handle(1, ControlMessage::SetVolume(0.8), 1.0));
    assert_eq!(fake.state().volume_sets, vec![0.8]);
    assert_eq!(s[0].1.volume, 0.8);
    assert_eq!(c.gain(), 0.8);
    // The Mac's volume keys change the device: the gain and the phone follow.
    fake.state().volume = 0.25;
    fake.state().changed = true;
    assert!(c.take_output_changes());
    let s = statuses(&c.output_changed(1.5));
    assert_eq!(s[0].1.volume, 0.25);
    assert_eq!(c.gain(), 0.25);
    // Mute from the keyboard, unmute from this computer.
    fake.state().muted = true;
    let s = statuses(&c.output_changed(2.0));
    assert!(s[0].1.muted);
    assert_eq!(c.gain(), 0.0);
    c.local(LocalCommand::SetMuted(false), 2.5);
    assert_eq!(fake.state().mute_sets, vec![false]);
    assert!(!c.muted());
    c.local(LocalCommand::SetVolume(0.6), 3.0);
    assert_eq!(fake.state().volume, 0.6);
    assert_eq!(c.gain(), 0.6);
}

/// The bridge picked by hand: volume keys yes, output switching no.
#[test]
fn a_volume_only_link_streams_on_any_output_and_never_switches() {
    let fake = FakeOutputSystem::new(FakeOutputs::with_speakers());
    let mut c = controller();
    c.attach_output(OutputLink { system: Box::new(fake.clone()), follow_default: false, remembered: None }, 0.0);
    c.session_opened(1, peer());
    c.handle(1, ControlMessage::Hello(PhoneHello::new("P1", "Phone 1", "iPhone A")), 0.0);
    c.receivers_changed(&["iPhone A".into()], 0.0);
    c.handle(1, ControlMessage::Connect, 1.0);
    let s = statuses(&c.tick(3.0));
    assert_eq!(c.stream_target(), Some(&service("iPhone A")), "streams with the speakers as the output");
    assert!(s[0].1.output_is_ours);
    assert_eq!(s[0].1.output_device_name.as_deref(), Some("capture"));
    assert_eq!(c.gain(), 0.5);
    c.handle(1, ControlMessage::Disconnect, 4.0);
    assert!(c.is_released(), "nothing to restore: pause as before");
    assert!(fake.state().default_sets.is_empty());
    c.use_bridge_output(5.0);
    assert!(fake.state().default_sets.is_empty());
}

/// At a stop the queued phone messages are replayed for the selection
/// only: no OS effect after the sender is gone.
#[test]
fn a_detached_output_is_never_switched() {
    let (mut c, fake) = follow(FakeOutputs::with_speakers(), None);
    c.detach_output();
    c.handle(1, ControlMessage::Connect, 1.0);
    assert!(fake.state().default_sets.is_empty());
    assert_eq!(c.output_state(), None);
}

/// Without a port the controller is what `suite send` always had.
#[test]
fn without_a_port_the_output_is_always_ours() {
    let mut c = controller();
    c.session_opened(1, peer());
    c.handle(1, ControlMessage::Hello(PhoneHello::new("P1", "Phone 1", "iPhone A")), 0.0);
    let s = statuses(&c.receivers_changed(&["iPhone A".into()], 0.0));
    assert!(s[0].1.output_is_ours && s[0].1.driver_installed);
    assert_eq!(c.stream_target(), Some(&service("iPhone A")));
    assert!(!c.take_output_changes());
}
