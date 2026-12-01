//! End to end on loopback: a fake sender streams real Opus datagrams to a
//! `UdpReceiver`; the jitter buffer feeds the playout thread
//! (`ReceiverPlayout`: pump + supervisor) and a device thread that consumes
//! the ring in real time. Audio must arrive non-silent with no ring
//! underruns, and keepalives must come back to the sender.

mod support;

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::{Clock, SystemClock};
use bridge_core::{AudioCodec, AudioDatagram, AudioPacket, JitterBuffer, JitterBufferConfig, JitterLatencyMode};
use bridge_engine::{OpusPlayoutDecoder, PlayoutOptions, ReceiverPlayout, UdpReceiver, UdpReceiverConfig};
use bridge_proto::keepalive::ReceiverKeepalive;
use support::{Meter, ThreadedSink};

const TAG: u32 = 0x0BAD_CAFE;

/// One 5 ms stereo frame of a 440 Hz sine at amplitude 0.5.
fn sine_frame(frame: usize) -> Vec<f32> {
    (0..240)
        .flat_map(|i| {
            let n = (frame * 240 + i) as f64;
            let v = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * n / 48_000.0).sin()) as f32;
            [v, v]
        })
        .collect()
}

#[test]
fn opus_stream_plays_through_the_pipeline_and_keepalives_return() {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low)));
    let receiver = UdpReceiver::start(
        Arc::clone(&buffer),
        Arc::clone(&clock),
        UdpReceiverConfig { preferred_port: 0, ipv6: false, ..Default::default() },
    )
    .unwrap();
    let meter = Arc::new(Meter::default());
    let sink_meter = Arc::clone(&meter);
    let playout = ReceiverPlayout::start(
        Arc::clone(&buffer),
        OpusPlayoutDecoder::boxed(),
        move || ThreadedSink::new(48_000, 480, sink_meter),
        None,
        Arc::clone(&clock),
        PlayoutOptions::default(),
    )
    .unwrap();

    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    sender.set_nonblocking(true).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    let mut encoder = bridge_opus::Encoder::new(128_000).unwrap();
    let mut keepalives = 0;
    let mut incoming = [0u8; 64];
    let start = Instant::now();
    for sequence in 0..400u32 {
        let payload = encoder.encode(&sine_frame(sequence as usize)).unwrap().to_vec();
        let packet = AudioPacket::new(AudioCodec::Opus, sequence, u64::from(sequence) * 240, payload);
        sender.send_to(&AudioDatagram::with_primary(&packet, &[], TAG).encoded(), target).unwrap();
        while let Ok((length, _)) = sender.recv_from(&mut incoming) {
            if ReceiverKeepalive::decode(&incoming[..length]).is_some() {
                keepalives += 1;
            }
        }
        let next = start + Duration::from_millis(5 * u64::from(sequence + 1));
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    std::thread::sleep(Duration::from_millis(200));

    let stats = buffer.stats();
    let device = playout.counters().snapshot();
    let concealment = playout.reader().stats();
    println!(
        "callback {} received {} played {} keepalives {keepalives} peak {:.3} loud frames {} ring {:.1} ms (target {:.1} ms) \
         device {:?} concealment {:?}",
        playout.pump().callback_frames(),
        stats.received,
        stats.played,
        meter.peak(),
        meter.loud_frames.load(Ordering::Relaxed),
        playout.pump().ring_fill_ms(),
        playout.pump().target_ms(),
        device,
        concealment,
    );
    assert_eq!(stats.received, 400);
    assert!(stats.played > 300, "played {}", stats.played);
    assert!(keepalives >= 10, "only {keepalives} keepalives");
    assert!(meter.peak() > 0.3, "peak {}", meter.peak());
    // ~2 s of a 0.5 sine, minus start-up and the tail.
    assert!(meter.loud_frames.load(Ordering::Relaxed) > 48_000, "too little audio");
    assert_eq!(playout.reader().stream().map(|s| s.codec), Some(AudioCodec::Opus));
    assert_eq!(device.underrun_frames, 0, "ring underruns");
    assert_eq!(device.errors, 0);
    assert_eq!(playout.status().restarts, 0);
    playout.stop();
    receiver.stop();
}
