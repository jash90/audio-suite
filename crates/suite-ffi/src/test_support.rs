//! Loopback helpers for the Rust integration tests and the host Swift /
//! Kotlin binding tests (feature `test-support`, never in app builds):
//! a sender that streams a sine to a receiver port, and a fake Mac control
//! server that answers the hello with a status and records what it gets.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_core::{AudioCodec, AudioDatagram, AudioPacket};
use bridge_proto::control::{ControlMessage, SourceStatus};
use bridge_proto::framing::ControlFrameDecoder;

/// Source tag of the test streams.
pub const TEST_TAG: u32 = 0x0BAD_CAFE;

/// One 5 ms stereo frame of a 440 Hz sine at amplitude 0.5.
pub fn sine_frame(frame: usize) -> Vec<f32> {
    (0..240)
        .flat_map(|i| {
            let n = (frame * 240 + i) as f64;
            let v = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * n / 48_000.0).sin()) as f32;
            [v, v]
        })
        .collect()
}

/// The datagrams of a test stream: Opus (128 kbit/s) for the first
/// `opus_frames` frames, PCM16 after that (a quality change on the Mac).
pub fn test_stream(frames: u32, opus_frames: u32) -> Vec<Vec<u8>> {
    let mut encoder = bridge_opus::Encoder::new(128_000).expect("opus encoder");
    (0..frames)
        .map(|sequence| {
            let frame = sine_frame(sequence as usize);
            let packet = if sequence < opus_frames {
                let payload = encoder.encode(&frame).expect("opus encode").to_vec();
                AudioPacket::new(AudioCodec::Opus, sequence, u64::from(sequence) * 240, payload)
            } else {
                let payload: Vec<u8> = frame.iter().flat_map(|v| ((v * 32_767.0) as i16).to_le_bytes()).collect();
                AudioPacket::new(AudioCodec::Pcm16, sequence, u64::from(sequence) * 240, payload)
            };
            AudioDatagram::with_primary(&packet, &[], TEST_TAG).encoded()
        })
        .collect()
}

/// Streams `frames` 5 ms frames of [`test_stream`] to `127.0.0.1:port` in
/// real time on a background thread and returns at once.
#[uniffi::export]
pub fn start_test_tone(port: u16, frames: u32, opus_frames: u32) {
    let datagrams = test_stream(frames, opus_frames);
    std::thread::spawn(move || {
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
            return;
        };
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let start = Instant::now();
        for (i, datagram) in datagrams.iter().enumerate() {
            let _ = socket.send_to(datagram, target);
            let next = start + Duration::from_millis(5 * (i as u64 + 1));
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
    });
}

/// Makes every receive on the session's UDP socket fail, as on a socket
/// iOS reclaimed; the session then rebinds it and reports
/// [`crate::ReceiverEvent::SocketRebound`].
#[uniffi::export]
pub fn inject_receive_failure(receiver: Arc<crate::Receiver>) {
    receiver.inject_receive_failure();
}

/// A fake Mac control server on loopback: accepts connections, answers
/// each hello with a status named `name`, and records the message types it
/// receives ("hello", "setVolume", ...).
#[derive(uniffi::Object)]
pub struct FakeMac {
    port: u16,
    received: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn message_type(message: &ControlMessage) -> &'static str {
    match message {
        ControlMessage::Hello(_) => "hello",
        ControlMessage::Connect => "connect",
        ControlMessage::Disconnect => "disconnect",
        ControlMessage::Release { .. } => "release",
        ControlMessage::SetVolume(_) => "setVolume",
        ControlMessage::SetMuted(_) => "setMuted",
        ControlMessage::SetQuality(_) => "setQuality",
        ControlMessage::SetInternetQuality(_) => "setInternetQuality",
        ControlMessage::Media(_) => "media",
        ControlMessage::MicState(_) => "micState",
        ControlMessage::Status(_) => "status",
        ControlMessage::Claim => "claim",
        ControlMessage::NowPlaying(_) => "nowPlaying",
        ControlMessage::MicStart => "micStart",
        ControlMessage::MicStop => "micStop",
    }
}

fn serve(mut stream: TcpStream, name: &str, received: &Mutex<Vec<String>>, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut decoder = ControlFrameDecoder::new();
    let mut chunk = [0u8; 4096];
    while !stop.load(Ordering::Relaxed) {
        let length = match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(length) => length,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(_) => return,
        };
        let Ok(payloads) = decoder.append(&chunk[..length]) else {
            return;
        };
        for payload in payloads {
            let Ok(message) = ControlMessage::decode(&payload) else {
                continue;
            };
            received.lock().unwrap_or_else(|e| e.into_inner()).push(message_type(&message).to_owned());
            if matches!(message, ControlMessage::Hello(_)) {
                let status = SourceStatus {
                    name: name.to_owned(),
                    source_id: "fake-mac".to_owned(),
                    protocol_version: Some(bridge_proto::control::ControlProtocol::VERSION),
                    volume: 0.75,
                    ..Default::default()
                };
                if stream.write_all(&ControlMessage::Status(status).frame()).is_err() {
                    return;
                }
            }
        }
    }
}

#[uniffi::export]
impl FakeMac {
    #[uniffi::constructor]
    pub fn start(name: String) -> Arc<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fake Mac");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("local addr").port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (received, stop) = (Arc::clone(&received), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            serve(stream, &name, &received, &stop);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
            })
        };
        Arc::new(Self { port, received, stop, thread: Mutex::new(Some(thread)) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Message types received so far, in order.
    pub fn received(&self) -> Vec<String> {
        self.received.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FakeMac {
    fn drop(&mut self) {
        self.stop();
    }
}
