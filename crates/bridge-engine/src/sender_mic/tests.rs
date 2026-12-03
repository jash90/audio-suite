use std::net::{Ipv4Addr, SocketAddr};

use bridge_core::{AudioCodec, AudioPacket};
use bridge_proto::control::{ControlProtocolError, PhoneHello};
use bridge_proto::mic::{MicFormat, MicPacker};
use bridge_proto::quality::StreamQuality;

use super::*;
use crate::sender_control::SenderIdentity;

// MARK: - MicLink (pure)

fn phone(id: SessionId, streaming_to: bool) -> MicPhone {
    MicPhone { id, name: format!("Phone {id}"), streaming_to }
}

fn context(phones: Vec<MicPhone>) -> MicContext {
    let streaming = phones.iter().any(|p| p.streaming_to);
    MicContext { phones, streaming }
}

fn armed() -> MicState {
    MicState::new(true, false, false, None)
}

fn sending(muted: bool) -> MicState {
    MicState::new(true, true, muted, None)
}

fn start(id: SessionId) -> SenderCommand {
    SenderCommand::Send(id, ControlMessage::MicStart)
}

fn stop(id: SessionId) -> SenderCommand {
    SenderCommand::Send(id, ControlMessage::MicStop)
}

const QUIET: MicLive = MicLive { packet_age: None, muted: false };

fn live(age: f64, muted: bool) -> MicLive {
    MicLive { packet_age: Some(age), muted }
}

#[test]
fn an_app_opening_the_mic_asks_the_streamed_armed_phone_and_closing_stops_after_the_grace() {
    let mut link = MicLink::new();
    let ctx = context(vec![phone(1, true)]);
    assert_eq!(link.mic_state(1, armed(), &ctx, QUIET), Vec::new(), "nobody uses the mic yet");
    assert_eq!(link.refresh(Some(false), 0.0, &ctx, QUIET), MicStep::default());
    let step = link.refresh(Some(true), 1.0, &ctx, QUIET);
    assert_eq!(step, MicStep { commands: vec![start(1)], action: Some(MicDemandAction::Start) });
    assert_eq!(link.requested(), Some(1));
    // Still open: nothing new.
    assert_eq!(link.refresh(Some(true), 2.0, &ctx, QUIET), MicStep::default());
    // Closed: the grace runs, a reopen inside it changes nothing.
    assert_eq!(link.refresh(Some(false), 3.0, &ctx, QUIET), MicStep::default());
    assert_eq!(link.refresh(Some(false), 4.9, &ctx, QUIET), MicStep::default());
    assert_eq!(link.refresh(Some(true), 4.95, &ctx, QUIET), MicStep::default());
    assert_eq!(link.refresh(Some(false), 5.0, &ctx, QUIET), MicStep::default());
    assert_eq!(link.refresh(Some(false), 6.99, &ctx, QUIET), MicStep::default());
    let step = link.refresh(Some(false), 7.0, &ctx, QUIET);
    assert_eq!(step, MicStep { commands: vec![stop(1)], action: Some(MicDemandAction::Stop) });
    assert_eq!(link.requested(), None);
    assert!(!link.active());
}

#[test]
fn only_a_phone_that_is_streamed_to_and_armed_is_asked() {
    let mut link = MicLink::new();
    // Phone 1 armed but not streamed to; phone 2 streamed to, not armed.
    let ctx = context(vec![phone(1, false), phone(2, true)]);
    link.mic_state(1, armed(), &ctx, QUIET);
    link.mic_state(2, MicState::new(false, false, false, Some("Microphone access is off".into())), &ctx, QUIET);
    let step = link.refresh(Some(true), 0.0, &ctx, QUIET);
    assert_eq!(step.commands, Vec::new());
    assert_eq!(step.action, Some(MicDemandAction::Start));
    assert_eq!(link.status().text(), "Mic: in use by a call — turn on Talk through iPhone on the phone");
    // Phone 2 arms: asked at once.
    assert_eq!(link.mic_state(2, armed(), &ctx, QUIET), vec![start(2)]);
    assert_eq!(link.status().text(), "Mic: in use by a call — waiting for the iPhone");
}

#[test]
fn a_phone_that_never_reports_its_mic_never_gets_mic_messages() {
    // A phone before protocol version 4 cannot send `micState`: such a
    // message does not even decode, so it is never armed.
    let payload = |v: i64| format!(r#"{{"type":"micState","v":{v},"mic":{{"armed":true,"muted":false,"sending":false}}}}"#);
    assert_eq!(ControlMessage::decode(payload(3).as_bytes()), Err(ControlProtocolError::Malformed));
    assert_eq!(ControlMessage::decode(payload(4).as_bytes()), Ok(ControlMessage::MicState(armed())));
    let mut link = MicLink::new();
    let ctx = context(vec![phone(1, true)]);
    for t in 0..5 {
        assert_eq!(link.refresh(Some(true), t as f64, &ctx, QUIET).commands, Vec::new());
    }
    assert_eq!(link.requested(), None);
}

#[test]
fn a_stream_switch_moves_the_request_to_the_new_phone() {
    let mut link = MicLink::new();
    let first = context(vec![phone(1, true), phone(2, false)]);
    link.mic_state(1, armed(), &first, QUIET);
    link.mic_state(2, armed(), &first, QUIET);
    assert_eq!(link.refresh(Some(true), 0.0, &first, QUIET).commands, vec![start(1)]);
    let second = context(vec![phone(1, false), phone(2, true)]);
    assert_eq!(link.refresh(Some(true), 0.1, &second, QUIET).commands, vec![stop(1), start(2)]);
    // Streaming stops: the phone asked is told to stop.
    let none = context(vec![phone(1, false), phone(2, false)]);
    assert_eq!(link.refresh(Some(true), 0.2, &none, QUIET).commands, vec![stop(2)]);
    assert_eq!(link.status().text(), "Mic: in use by a call — stream to an iPhone to use its mic");
}

#[test]
fn a_disarm_clears_the_request_silently_and_a_re_arm_asks_again() {
    let mut link = MicLink::new();
    let ctx = context(vec![phone(1, true)]);
    link.mic_state(1, armed(), &ctx, QUIET);
    link.refresh(Some(true), 0.0, &ctx, QUIET);
    link.mic_state(1, sending(false), &ctx, QUIET);
    // The phone turned the mic off: no micStop (it stopped itself).
    assert_eq!(link.mic_state(1, MicState::new(false, false, false, None), &ctx, QUIET), Vec::new());
    assert_eq!(link.requested(), None);
    // Armed again: asked again, once.
    assert_eq!(link.mic_state(1, armed(), &ctx, QUIET), vec![start(1)]);
    // The app relaunched (armed, not sending) while still asked: again.
    assert_eq!(link.mic_state(1, armed(), &ctx, QUIET), vec![start(1)]);
    // Sending: nothing to repeat.
    assert_eq!(link.mic_state(1, sending(false), &ctx, QUIET), Vec::new());
}

#[test]
fn the_status_follows_the_driver_the_demand_and_the_live_window() {
    let mut link = MicLink::new();
    let ctx = context(vec![phone(1, true)]);
    link.refresh(None, 0.0, &ctx, QUIET);
    assert_eq!(*link.status(), MicStatus::DriverMissing);
    link.refresh(Some(false), 0.1, &ctx, QUIET);
    assert_eq!(link.status().text(), "Mic: off");
    link.mic_state(1, sending(false), &ctx, QUIET);
    link.refresh(Some(true), 0.2, &ctx, live(0.99, false));
    assert_eq!(*link.status(), MicStatus::Live { phone: "Phone 1".into(), muted: false });
    assert_eq!(link.status().text(), "Mic: Phone 1 sending");
    link.refresh(Some(true), 0.3, &ctx, live(0.5, true));
    assert_eq!(link.status().text(), "Mic: Phone 1 is muted");
    // Nothing for a second: waiting again.
    link.refresh(Some(true), 0.4, &ctx, live(MIC_LIVE_WINDOW, false));
    assert_eq!(link.status().text(), "Mic: in use by a call — waiting for the iPhone");
    // The phone's problem wins over "waiting".
    link.mic_state(1, MicState::new(true, false, false, Some("Microphone access is off".into())), &ctx, QUIET);
    assert_eq!(link.status().text(), "Mic: in use by a call — Microphone access is off");
    assert_eq!(MicStatus::DriverMissing.text(), "Mic: needs the updated driver");
}

#[test]
fn a_closed_or_vanished_session_is_forgotten() {
    let mut link = MicLink::new();
    let ctx = context(vec![phone(1, true)]);
    link.mic_state(1, armed(), &ctx, QUIET);
    link.refresh(Some(true), 0.0, &ctx, QUIET);
    link.session_closed(1);
    assert_eq!(link.requested(), None);
    // A message from a session that never said hello is ignored.
    assert_eq!(link.mic_state(9, armed(), &ctx, QUIET), Vec::new());
    // A session replaced by a reconnect (no close event) drops out.
    link.mic_state(1, armed(), &ctx, QUIET);
    assert_eq!(link.requested(), Some(1));
    let replaced = context(vec![phone(2, true)]);
    assert_eq!(link.refresh(Some(true), 0.1, &replaced, QUIET).commands, Vec::new());
    assert_eq!(link.requested(), None);
    assert_eq!(link.mic_state(2, armed(), &replaced, QUIET), vec![start(2)]);
    assert_eq!(link.shutdown(), vec![stop(2)]);
}

// MARK: - MicRunner with a fake system

#[derive(Default)]
struct FakeState {
    device: Option<bool>,
    reader: Option<MicReader>,
    starts: usize,
    stops: usize,
    fail: Option<String>,
}

#[derive(Clone, Default)]
struct FakeSystem(Arc<Mutex<FakeState>>);

impl MicSystem for FakeSystem {
    fn device(&mut self) -> Option<bool> {
        lock(&self.0).device
    }

    fn start_feeder(&mut self, reader: MicReader) -> Result<(), String> {
        let mut state = lock(&self.0);
        if let Some(error) = state.fail.clone() {
            return Err(error);
        }
        state.starts += 1;
        state.reader = Some(reader);
        Ok(())
    }

    fn stop_feeder(&mut self) {
        let mut state = lock(&self.0);
        state.stops += 1;
        state.reader = None;
    }
}

/// A controller streaming to "iPhone ABCD", whose phone (session 1, mic
/// protocol) said hello.
fn streaming_controller() -> SenderController {
    let identity = SenderIdentity { source_id: "SRC-MIC".into(), name: "Desk".into(), output_device_name: None };
    let mut controller = SenderController::new(identity, None, StreamQuality::Opus96, 0.0);
    controller.session_opened(1, SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 50_000)));
    let mut hello = PhoneHello::new("P1", "Kasia's iPhone", "iPhone ABCD");
    hello.protocol_version = Some(6);
    controller.handle(1, ControlMessage::Hello(hello), 0.0);
    controller.receivers_changed(&["iPhone ABCD".into()], 0.0);
    controller
}

fn pcm_datagram(packer: &mut MicPacker, sequence: u32, value: i16) -> Vec<u8> {
    let payload: Vec<u8> = (0..MicFormat::SAMPLES_PER_FRAME).flat_map(|_| value.to_le_bytes()).collect();
    let frame = AudioPacket::new(AudioCodec::Pcm16, sequence, sequence as u64 * 480, payload);
    packer.pack(frame, false).remove(0)
}

#[test]
fn the_runner_starts_the_feeder_with_the_demand_and_stops_it_after_the_fade() {
    let controller = streaming_controller();
    let system = FakeSystem::default();
    let engine = Arc::new(MicEngine::new());
    let mut runner = MicRunner::new(Box::new(system.clone()), Arc::clone(&engine));
    lock(&system.0).device = Some(false);
    assert_eq!(runner.poll(&controller, 0.0), Vec::new());
    assert_eq!(lock(&runner.report()).status, MicStatus::Off);
    assert_eq!(runner.message(1, &ControlMessage::MicState(armed()), &controller, 0.1), Vec::new());

    // A call opens the mic: the feeder starts, the engine accepts, the
    // phone is asked.
    lock(&system.0).device = Some(true);
    assert_eq!(runner.poll(&controller, 1.0), vec![start(1)]);
    assert!(engine.is_accepting());
    assert_eq!(lock(&system.0).starts, 1);
    assert_eq!(lock(&runner.report()).status.text(), "Mic: in use by a call — waiting for the iPhone");

    // The phone's audio reaches the feeder's reader.
    let mut packer = MicPacker::new();
    for sequence in 0..20 {
        engine.ingest(&pcm_datagram(&mut packer, sequence, 8_192), 1.0 + sequence as f64 * 0.01);
    }
    runner.poll(&controller, 1.2);
    assert_eq!(lock(&runner.report()).status.text(), "Mic: Kasia's iPhone sending");
    let mut out = vec![0f32; 480];
    let mut peak = 0f32;
    for _ in 0..10 {
        lock(&system.0).reader.as_mut().expect("feeder runs").read(&mut out);
        peak = out.iter().fold(peak, |p, v| p.max(v.abs()));
    }
    assert!((peak - 0.25).abs() < 1e-3, "peak {peak}");
    assert!(engine.level() > 0.1);

    // Closed, grace over: micStop, the reader fades, the feeder stops 40 ms on.
    lock(&system.0).device = Some(false);
    assert_eq!(runner.poll(&controller, 2.0), Vec::new());
    assert_eq!(runner.poll(&controller, 4.0), vec![stop(1)]);
    assert!(!engine.is_accepting());
    assert_eq!(lock(&system.0).stops, 0, "still fading");
    runner.poll(&controller, 4.0 + FEEDER_STOP_DELAY);
    assert_eq!(lock(&system.0).stops, 1);
    assert_eq!(engine.level(), 0.0);
    assert_eq!(lock(&runner.report()).status, MicStatus::Off);
}

#[test]
fn a_reopen_during_the_fade_keeps_the_feeder() {
    let controller = streaming_controller();
    let system = FakeSystem::default();
    let engine = Arc::new(MicEngine::new());
    let mut runner = MicRunner::new(Box::new(system.clone()), Arc::clone(&engine));
    runner.message(1, &ControlMessage::MicState(armed()), &controller, 0.0);
    lock(&system.0).device = Some(true);
    runner.poll(&controller, 0.0);
    lock(&system.0).device = Some(false);
    runner.poll(&controller, 0.1);
    assert_eq!(runner.poll(&controller, 2.1), vec![stop(1)]);
    // Reopened 10 ms later, inside the fade: one feeder, asked again.
    lock(&system.0).device = Some(true);
    assert_eq!(runner.poll(&controller, 2.11), vec![start(1)]);
    runner.poll(&controller, 2.2);
    let state = lock(&system.0);
    assert_eq!((state.starts, state.stops), (1, 0));
    assert!(engine.is_accepting());
}

#[test]
fn a_feeder_that_cannot_start_is_reported_and_the_phone_is_still_asked() {
    let controller = streaming_controller();
    let system = FakeSystem::default();
    lock(&system.0).fail = Some("the device is missing".into());
    lock(&system.0).device = Some(true);
    let mut runner = MicRunner::new(Box::new(system.clone()), Arc::new(MicEngine::new()));
    runner.message(1, &ControlMessage::MicState(armed()), &controller, 0.0);
    assert_eq!(runner.poll(&controller, 0.0), vec![start(1)]);
    assert_eq!(lock(&runner.report()).feeder_error.as_deref(), Some("the device is missing"));
    // The call ends: the error goes with it.
    lock(&system.0).device = Some(false);
    runner.poll(&controller, 0.5);
    assert_eq!(runner.poll(&controller, 2.5), vec![stop(1)]);
    assert_eq!(lock(&runner.report()).feeder_error, None);
    lock(&system.0).device = Some(true);
    assert_eq!(runner.poll(&controller, 3.0), vec![start(1)]);
    // The sender stops: micStop goes out, no feeder to stop.
    assert_eq!(runner.shutdown(), vec![stop(1)]);
    assert_eq!(lock(&system.0).stops, 0);
}

#[test]
fn mic_state_from_a_session_without_hello_is_ignored() {
    let mut controller = streaming_controller();
    controller.session_opened(2, SocketAddr::from((Ipv4Addr::new(192, 168, 1, 21), 50_000)));
    let system = FakeSystem::default();
    lock(&system.0).device = Some(true);
    let mut runner = MicRunner::new(Box::new(system), Arc::new(MicEngine::new()));
    runner.poll(&controller, 0.0);
    assert_eq!(runner.message(2, &ControlMessage::MicState(armed()), &controller, 0.1), Vec::new());
    assert_eq!(runner.message(1, &ControlMessage::Connect, &controller, 0.1), Vec::new());
}
