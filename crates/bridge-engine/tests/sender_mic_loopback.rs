//! "Talk through iPhone" through the real sender service on loopback: a
//! fake phone (the M2 control client plus a UDP socket that is the stream's
//! receiver) reports an armed mic and, once asked, sends real PCM16 mic
//! datagrams back on the stream's flow; a fake `MicSystem` stands in for
//! the driver (whether a call has the mic open, and the feeder, whose
//! reader the test pulls). Never opens a device.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_io::SystemClock;
use bridge_core::{source_tag, AudioCodec, AudioPacket, AudioPacketFlags, JitterBuffer, JitterBufferConfig, JitterLatencyMode};
use bridge_engine::mic_engine::MicReader;
use bridge_engine::sender_control::SenderIdentity;
use bridge_engine::sender_core::ToneSource;
use bridge_engine::sender_mic::{MicStatus, MicSystem, MicSystemSource};
use bridge_engine::sender_service::{SenderService, SenderServiceConfig};
use bridge_engine::voice_socket::expected_voice_marking;
use bridge_engine::{receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, UdpReceiver, UdpReceiverConfig};
use bridge_proto::control::{ControlMessage, MicState};
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::mic::{MicFormat, MicPacker};
use discovery::{BrowseEvent, ServiceInstance};

const DEADLINE: Duration = Duration::from_secs(30);

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Default)]
struct FakeDriver {
    /// The mic device: `None` missing, `Some(in use)`.
    device: Option<bool>,
    reader: Option<MicReader>,
    starts: usize,
    stops: usize,
}

#[derive(Clone, Default)]
struct FakeMic(Arc<Mutex<FakeDriver>>);

impl FakeMic {
    fn state(&self) -> std::sync::MutexGuard<'_, FakeDriver> {
        self.0.lock().unwrap()
    }
}

impl MicSystem for FakeMic {
    fn device(&mut self) -> Option<bool> {
        self.state().device
    }
    fn start_feeder(&mut self, reader: MicReader) -> Result<(), String> {
        let mut state = self.state();
        state.starts += 1;
        state.reader = Some(reader);
        Ok(())
    }
    fn stop_feeder(&mut self) {
        let mut state = self.state();
        state.stops += 1;
        state.reader = None;
    }
}

/// The next mic control message (skipping statuses and the rest).
fn next_mic_message(events: &Receiver<ControlEvent>) -> ControlMessage {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "no micStart / micStop");
        if let Ok(ControlEvent::Message(message @ (ControlMessage::MicStart | ControlMessage::MicStop))) =
            events.recv_timeout(Duration::from_millis(50))
        {
            return message;
        }
    }
}

/// The phone's receiver socket: drains the stream, answers keepalives,
/// and returns where the stream comes from.
fn stream_source(socket: &UdpSocket) -> SocketAddr {
    let mut buffer = [0u8; 2048];
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "no stream arrived");
        if let Ok((_, from)) = socket.recv_from(&mut buffer) {
            let _ = socket.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::NONE), from);
            return from;
        }
    }
}

fn pcm_frame(sequence: u32, value: i16) -> AudioPacket {
    let payload: Vec<u8> = (0..MicFormat::SAMPLES_PER_FRAME).flat_map(|_| value.to_le_bytes()).collect();
    let flags = if sequence == 0 { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE };
    AudioPacket::new(AudioCodec::Pcm16, sequence, sequence as u64 * MicFormat::SAMPLES_PER_FRAME as u64, payload)
        .with_flags(flags)
}

#[test]
fn a_call_on_the_mac_gets_the_phones_microphone() {
    let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    receiver.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let service_name = "Loopback Mic Receiver M5T1";
    let (browse_tx, browse_rx) = mpsc::channel();
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: service_name.into(),
            host_name: "localhost.".into(),
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            port: receiver.local_addr().unwrap().port(),
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    let identity = SenderIdentity { source_id: "LOOPBACK-MIC".into(), name: "Mic Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    let mic = FakeMic::default();
    mic.state().device = Some(false);
    let source = mic.clone();
    config.mic = Some(MicSystemSource::new(move || Box::new(source.clone()) as Box<dyn MicSystem>));
    let service =
        SenderService::start(config, Box::new(ToneSource::new()), browse_rx, Arc::new(SystemClock::new())).unwrap();
    let status = || service.mic().expect("a mic system").status;
    wait_for("the mic status", || status() == MicStatus::Off);

    // The phone: hello, then its armed mic.
    let control = SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port()));
    let hello = receiver_hello("PHONE-MIC", service_name, "wifi", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), hello)).unwrap();
    wait_for("the phone", || service.status().phones.len() == 1);
    client.connect().unwrap();
    let sender_address = stream_source(&receiver);
    let mut packer = MicPacker::new();
    // Before any call: mic datagrams are not buffered.
    receiver.send_to(&packer.pack(pcm_frame(0, 1_000), false)[0], sender_address).unwrap();
    client.send(ControlMessage::MicState(MicState::new(true, false, false, None))).unwrap();

    // A call opens "iPhone Mic": the feeder starts and the phone is asked.
    mic.state().device = Some(true);
    assert_eq!(next_mic_message(&events), ControlMessage::MicStart);
    wait_for("the feeder", || mic.state().starts == 1);
    assert_eq!(status().text(), "Mic: in use by a call — waiting for the iPhone");
    assert_eq!(service.mic().unwrap().counts.datagrams, 0, "nothing accepted before the call");

    // The phone sends 300 ms of PCM16 at half scale on the stream's flow.
    client.send(ControlMessage::MicState(MicState::new(true, true, false, None))).unwrap();
    packer.reset();
    for sequence in 0..30 {
        for datagram in packer.pack(pcm_frame(sequence, 16_384), false) {
            receiver.send_to(&datagram, sender_address).unwrap();
        }
    }
    wait_for("the mic datagrams", || service.mic().unwrap().counts.datagrams == 30);
    wait_for("the live status", || status().text() == format!("Mic: {service_name} sending"));
    let mut out = vec![0f32; 480];
    let mut peak = 0f32;
    for _ in 0..20 {
        mic.state().reader.as_mut().expect("the feeder's reader").read(&mut out);
        peak = out.iter().fold(peak, |p, v| p.max(v.abs()));
    }
    assert!((peak - 0.5).abs() < 1e-3, "the call hears the phone: peak {peak}");
    assert!(service.mic_level() > 0.1);

    // Muted on the phone: the datagrams say so.
    receiver.send_to(&packer.pack(pcm_frame(30, 0), true)[0], sender_address).unwrap();
    wait_for("the muted status", || status() == MicStatus::Live { phone: service_name.into(), muted: true });

    // The call hangs up: micStop after the 2 s grace, then the feeder stops.
    let closed = Instant::now();
    mic.state().device = Some(false);
    assert_eq!(next_mic_message(&events), ControlMessage::MicStop);
    assert!(closed.elapsed() >= Duration::from_millis(1_900), "micStop before the grace: {:?}", closed.elapsed());
    wait_for("the feeder to stop", || mic.state().stops == 1);
    wait_for("the off status", || status() == MicStatus::Off);
    assert_eq!(service.mic_level(), 0.0);
    // After the call: refused again.
    receiver.send_to(&packer.pack(pcm_frame(31, 1_000), false)[0], sender_address).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(service.mic().unwrap().counts.datagrams, 31);

    client.stop();
    service.stop();
}

/// The phone side as it is since M4.4: the Rust receiver session plays the
/// Mac's stream and sends the mic datagrams back from its own socket on
/// that Mac's flow (`UdpReceiver::send_to_source`, voice service class).
/// The Mac's sender takes them like the Swift receiver's.
#[test]
fn the_mic_from_the_rust_receiver_session_reaches_the_call() {
    let clock = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low)));
    let phone = UdpReceiver::start(
        buffer,
        Arc::clone(&clock) as Arc<dyn audio_io::Clock>,
        UdpReceiverConfig { preferred_port: 0, ipv6: false, ..Default::default() },
    )
    .unwrap();
    let service_name = "Rust Session Mic Receiver M5T2";
    let (browse_tx, browse_rx) = mpsc::channel();
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: service_name.into(),
            host_name: "localhost.".into(),
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            port: phone.port(),
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    let source_id = "RUST-SESSION-MIC";
    let identity = SenderIdentity { source_id: source_id.into(), name: "Mic Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    let mic = FakeMic::default();
    mic.state().device = Some(true);
    let source = mic.clone();
    config.mic = Some(MicSystemSource::new(move || Box::new(source.clone()) as Box<dyn MicSystem>));
    let service = SenderService::start(config, Box::new(ToneSource::new()), browse_rx, clock).unwrap();

    let control = SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port()));
    let hello = receiver_hello("PHONE-RUST", service_name, "wifi", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), hello)).unwrap();
    wait_for("the phone", || service.status().phones.len() == 1);
    client.connect().unwrap();
    client.send(ControlMessage::MicState(MicState::new(true, false, false, None))).unwrap();
    assert_eq!(next_mic_message(&events), ControlMessage::MicStart);
    client.send(ControlMessage::MicState(MicState::new(true, true, false, None))).unwrap();

    // The session knows the Mac's flow once its stream arrives.
    let tag = source_tag(source_id);
    let mut packer = MicPacker::new();
    wait_for("the Mac's flow at the phone", || phone.send_to_source(&[], tag));
    assert_eq!(phone.reply_voice_marking(tag), Some(expected_voice_marking()), "replies leave with the voice class");
    for sequence in 0..30 {
        assert!(phone.send_to_source(&packer.pack(pcm_frame(sequence, 16_384), false), tag));
    }
    wait_for("the mic datagrams", || service.mic().unwrap().counts.datagrams == 30);
    wait_for("the feeder", || mic.state().reader.is_some());
    let mut out = vec![0f32; 480];
    let mut peak = 0f32;
    for _ in 0..20 {
        mic.state().reader.as_mut().expect("the feeder's reader").read(&mut out);
        peak = out.iter().fold(peak, |p, v| p.max(v.abs()));
    }
    assert!((peak - 0.5).abs() < 1e-3, "the call hears the phone: peak {peak}");

    client.stop();
    service.stop();
}
