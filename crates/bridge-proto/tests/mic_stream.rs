//! Port of `MicStreamTests.swift` (`apple/mac-audio-bridge/Packages/BridgeCore`,
//! at standalone mac-audio-bridge 6a854b2, `edf4ddb` here), without the
//! control-message tests (they live with the control protocol) and without
//! the Opus codec: the two network simulations run the real packer, jitter
//! buffer and reader with fixed-size payloads (Opus CBR makes every frame
//! 50 B / 40 B) and a stub decoder. Plus golden byte
//! vectors derived by reading the Swift `MicDatagram.encoded()`.

use bridge_core::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketError, AudioPacketFlags,
    DatagramEntry, JitterBuffer, JitterBufferConfig, JitterBufferStats, StreamProfile,
};
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::mic::{
    LinearResampler, MicDatagram, MicDatagramFlags, MicDemand, MicDemandAction, MicFormat,
    MicFrameReader, MicJitterConfig, MicPacker, MicReaderStats, MicVoiceDecoder,
};
use std::collections::{BTreeSet, HashMap};

// MARK: - Helpers

struct SplitMix {
    state: u64,
}

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (self.next() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0) * (high - low)
    }

    fn unit(&mut self) -> f64 {
        self.uniform(0.0, 1.0)
    }
}

fn mic_frame(
    sequence: u32,
    codec: AudioCodec,
    bytes: usize,
    flags: AudioPacketFlags,
) -> AudioPacket {
    AudioPacket::new(
        codec,
        sequence,
        sequence as u64 * MicFormat::SAMPLES_PER_FRAME as u64,
        (0..bytes)
            .map(|i| (sequence as usize).wrapping_add(i) as u8)
            .collect(),
    )
    .with_flags(flags)
}

fn opus_frame(sequence: u32) -> AudioPacket {
    mic_frame(sequence, AudioCodec::Opus, 50, AudioPacketFlags::NONE)
}

/// Largest step of the pure sine itself (amplitude × 2 sin(π f / fs)).
fn sine_max_step(frequency: f64) -> f32 {
    (0.5 * 2.0 * (std::f64::consts::PI * frequency / AudioFormat::SAMPLE_RATE).sin()) as f32
}

/// Stands in for the Opus voice decoder: every packet decodes to 480
/// samples of silence, concealment always succeeds.
struct StubVoiceDecoder;

impl MicVoiceDecoder for StubVoiceDecoder {
    fn decode(&mut self, _packet: &[u8], out: &mut [f32]) -> usize {
        out.fill(0.0);
        out.len()
    }

    fn conceal(&mut self, out: &mut [f32]) -> usize {
        out.fill(0.0);
        out.len()
    }

    fn reset(&mut self) {}
}

// MARK: - MicDatagramTests

/// "LAN Opus: every datagram carries the frame and its three predecessors, ≤ 1200 B"
#[test]
fn lan_round_trip() {
    let mut packer = MicPacker::new();
    let mut seen: HashMap<u32, usize> = HashMap::new();
    for sequence in 0u32..20 {
        let flags = if sequence == 0 {
            AudioPacketFlags::DISCONTINUITY
        } else {
            AudioPacketFlags::NONE
        };
        let datagrams = packer.pack(
            mic_frame(sequence, AudioCodec::Opus, 50, flags),
            sequence == 7,
        );
        assert_eq!(datagrams.len(), 1);
        let data = &datagrams[0];
        assert!(data.len() <= AudioFormat::MAX_DATAGRAM_BYTES);
        assert!(MicDatagram::is_mic_datagram(data));
        let decoded = MicDatagram::decode(data).unwrap();
        assert_eq!(&decoded.encoded(), data);
        assert_eq!(
            decoded.flags.contains(MicDatagramFlags::MUTED),
            sequence == 7
        );
        let packets = decoded.packets();
        assert_eq!(packets.len(), (sequence as usize + 1).min(4));
        assert!(packets[0].sequence == sequence && !packets[0].is_redundant);
        assert_eq!(
            packets[0].flags.contains(AudioPacketFlags::DISCONTINUITY),
            sequence == 0
        );
        for packet in &packets {
            assert_eq!(packet.payload, opus_frame(packet.sequence).payload);
            assert_eq!(packet.sample_time, packet.sequence as u64 * 480);
            *seen.entry(packet.sequence).or_default() += 1;
        }
        if sequence >= 3 {
            assert_eq!(data.len(), 24 + 4 * (3 + 50));
        }
    }
    assert_eq!(seen[&10], 4);
}

/// "WAN Opus: two frames per datagram plus the four before them"
#[test]
fn wan_round_trip() {
    let mut packer = MicPacker::new();
    packer.profile = StreamProfile::Wan;
    let mut datagrams: Vec<Vec<u8>> = Vec::new();
    for sequence in 0u32..12 {
        datagrams.extend(packer.pack(
            mic_frame(sequence, AudioCodec::Opus, 40, AudioPacketFlags::NONE),
            false,
        ));
    }
    assert_eq!(datagrams.len(), 6);
    let last = MicDatagram::decode(&datagrams[5]).unwrap();
    assert!(last.profile == StreamProfile::Wan && last.primary_count == 2);
    let packets = last.packets();
    let primaries: Vec<u32> = packets
        .iter()
        .filter(|p| !p.is_redundant)
        .map(|p| p.sequence)
        .collect();
    assert_eq!(primaries, vec![10, 11]);
    let copies: BTreeSet<u32> = packets
        .iter()
        .filter(|p| p.is_redundant)
        .map(|p| p.sequence)
        .collect();
    assert_eq!(copies, BTreeSet::from([6, 7, 8, 9]));
    assert_eq!(datagrams[5].len(), 24 + 6 * 43);
    assert!(datagrams
        .iter()
        .all(|d| d.len() <= AudioFormat::MAX_DATAGRAM_BYTES));
}

/// "PCM16 fallback: one 960 B frame per datagram, no copies"
#[test]
fn pcm_round_trip() {
    let mut packer = MicPacker::new();
    for sequence in 0u32..5 {
        let datagrams = packer.pack(
            mic_frame(sequence, AudioCodec::Pcm16, 960, AudioPacketFlags::NONE),
            false,
        );
        let data = datagrams.first().expect("one datagram");
        assert_eq!(data.len(), 24 + 3 + 960);
        let packets = MicDatagram::decode(data).unwrap().packets();
        assert!(packets.len() == 1 && packets[0].codec == AudioCodec::Pcm16);
    }
}

/// "Mic datagrams and playback datagrams never parse as each other"
#[test]
fn streams_are_distinct() {
    let mut packer = MicPacker::new();
    let mic = packer.pack(opus_frame(1), false).remove(0);
    assert_eq!(
        AudioDatagram::decode(&mic),
        Err(AudioPacketError::UnsupportedVersion(5))
    );
    assert_eq!(ReceiverKeepalive::decode(&mic), None);
    let playback = AudioPacket::new(AudioCodec::Opus, 1, 240, vec![0; 120]).encoded();
    assert!(!MicDatagram::is_mic_datagram(&playback));
    assert_eq!(
        MicDatagram::decode(&playback),
        Err(AudioPacketError::UnsupportedVersion(AudioDatagram::VERSION))
    );
    assert!(!MicDatagram::is_mic_datagram(&ReceiverKeepalive::encode(
        KeepaliveFlags::NONE
    )));
    let mut truncated = mic;
    truncated.pop();
    assert_eq!(
        MicDatagram::decode(&truncated),
        Err(AudioPacketError::MalformedEntries)
    );
}

// MARK: - MicDemandTests

/// "Start when an app opens the mic, stop only after a 2 s grace"
#[test]
fn demand_grace() {
    let mut demand = MicDemand::default();
    assert_eq!(demand.update(false, 0.0), None);
    assert_eq!(demand.update(true, 1.0), Some(MicDemandAction::Start));
    assert_eq!(demand.update(true, 1.5), None);
    assert_eq!(demand.update(false, 2.0), None);
    assert_eq!(demand.tick(3.9), None);
    // Reopened within the grace (device picker change): no restart.
    assert_eq!(demand.update(true, 3.95), None);
    assert_eq!(demand.update(false, 5.0), None);
    assert_eq!(demand.tick(6.99), None);
    assert_eq!(demand.tick(7.0), Some(MicDemandAction::Stop));
    assert!(!demand.active());
    assert_eq!(demand.tick(9.0), None);
    assert_eq!(demand.update(true, 10.0), Some(MicDemandAction::Start));
}

// MARK: - LinearResamplerTests

/// "44.1 kHz → 48 kHz keeps the rate and the waveform continuous across blocks"
#[test]
fn resample() {
    let mut resampler = LinearResampler::new(44_100.0);
    let mut output: Vec<f32> = Vec::new();
    let mut block = vec![0f32; 441];
    let mut scratch = vec![0f32; resampler.max_output(441)];
    let mut index = 0usize;
    for _ in 0..100 {
        // 1 s
        for sample in block.iter_mut() {
            *sample =
                (0.5 * (2.0 * std::f64::consts::PI * 440.0 * index as f64 / 44_100.0).sin()) as f32;
            index += 1;
        }
        let written = resampler.process(&block, &mut scratch);
        output.extend_from_slice(&scratch[..written]);
    }
    assert!((output.len() as i64 - 48_000).abs() <= 1);
    let worst = output
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0f32, f32::max);
    assert!(worst <= sine_max_step(440.0) * 1.05);
    // Against the ideal sine at 48 kHz.
    let mut error = 0f32;
    for (i, value) in output.iter().enumerate() {
        let ideal = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()) as f32;
        error = error.max((value - ideal).abs());
    }
    assert!(error < 0.01);
    let mut passthrough = LinearResampler::new(48_000.0);
    assert!(passthrough.is_passthrough());
    let n = passthrough.process(&block, &mut scratch);
    assert!(n == 441 && scratch[..441] == block[..]);
}

// MARK: - Pipeline simulation (phone capture → wire → Mac jitter buffer → reader)

#[derive(Default)]
struct MicPipelineResult {
    jitter: JitterBufferStats,
    reader: MicReaderStats,
    /// Largest sample-to-sample step after warm-up.
    max_step: f32,
    min_depth: usize,
    max_depth: usize,
    max_target: usize,
    mean_fill_frames: f64,
    mean_delay: f64,
    underruns_after_warm_up: usize,
    concealed_after_warm_up: usize,
}

/// Runs the whole mic path for `seconds` of Mac time. The phone's clock runs
/// `ppm` fast; `delay` gives each datagram's one-way delay, `None` = lost.
/// Opus frames are fixed-size dummy payloads (`MicFormat::bitrate` / 800
/// bytes, what the CBR encoder produces) decoded by `StubVoiceDecoder`.
fn run_mic_pipeline(
    seconds: f64,
    ppm: f64,
    codec: AudioCodec,
    profile: StreamProfile,
    seed: u64,
    mut delay: impl FnMut(&mut SplitMix, f64) -> Option<f64>,
) -> MicPipelineResult {
    let frequency = 440.0;
    let warm_up = 3.0;
    let jitter_buffer = JitterBuffer::new(JitterBufferConfig::mic(profile));
    let decoder: Option<Box<dyn MicVoiceDecoder>> = if codec == AudioCodec::Opus {
        Some(Box::new(StubVoiceDecoder))
    } else {
        None
    };
    let mut reader = MicFrameReader::new(
        |payload: &mut [u8], skipped: &mut [u8]| jitter_buffer.pop_into(payload, skipped),
        || jitter_buffer.playout_depth(),
        decoder,
    );
    let opus_bytes = (MicFormat::bitrate(profile) / 800) as usize;
    let mut packer = MicPacker::new();
    packer.profile = profile;
    let mut random = SplitMix { state: seed };
    let mut pending: Vec<(f64, Vec<u8>)> = Vec::new();
    let mut pcm = vec![0f32; 480];
    let frame_period = MicFormat::FRAME_DURATION / (1.0 + ppm * 1e-6);
    let mut next_frame: u32 = 0;
    let mut phone_sample = 0usize;
    let chunk = 512;
    let mut out = vec![0f32; chunk];
    let mut result = MicPipelineResult {
        min_depth: usize::MAX,
        ..Default::default()
    };
    let mut previous = 0f32;
    let mut mac_samples = 0usize;
    let mut fill_sum = 0.0;
    let mut fill_count = 0usize;
    let mut delay_sum = 0.0;
    let mut delay_count = 0usize;
    let mut warm_up_stats: Option<(usize, usize)> = None;
    let total_samples = (seconds * MicFormat::SAMPLE_RATE) as usize;

    while mac_samples < total_samples {
        let now = mac_samples as f64 / MicFormat::SAMPLE_RATE;
        // Phone: every frame completed by `now` is encoded and sent.
        while (next_frame + 1) as f64 * frame_period <= now {
            let send_time = (next_frame + 1) as f64 * frame_period;
            for (i, sample) in pcm.iter_mut().enumerate() {
                *sample = (0.5
                    * (2.0 * std::f64::consts::PI * frequency * (phone_sample + i) as f64
                        / 48_000.0)
                        .sin()) as f32;
            }
            phone_sample += 480;
            let payload: Vec<u8> = if codec == AudioCodec::Opus {
                vec![0x5A; opus_bytes]
            } else {
                let mut data = vec![0u8; 960];
                for (i, sample) in pcm.iter().enumerate() {
                    let value = (sample * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                    data[i * 2..i * 2 + 2].copy_from_slice(&value.to_le_bytes());
                }
                data
            };
            let flags = if next_frame == 0 {
                AudioPacketFlags::DISCONTINUITY
            } else {
                AudioPacketFlags::NONE
            };
            let frame = AudioPacket::new(codec, next_frame, next_frame as u64 * 480, payload)
                .with_flags(flags);
            for datagram in packer.pack(frame, false) {
                assert!(datagram.len() <= AudioFormat::MAX_DATAGRAM_BYTES);
                if let Some(one_way) = delay(&mut random, send_time) {
                    pending.push((send_time + one_way, datagram));
                    delay_sum += one_way;
                    delay_count += 1;
                }
            }
            next_frame += 1;
        }
        // Network → Mac: deliver what has arrived (any order).
        let mut index = 0;
        while index < pending.len() {
            if pending[index].0 <= now {
                let (arrival, data) = pending.swap_remove(index);
                let datagram = MicDatagram::decode(&data).unwrap();
                for packet in datagram.packets() {
                    jitter_buffer.insert(&packet, arrival);
                }
            } else {
                index += 1;
            }
        }
        // Feeder IO cycle.
        reader.read(&mut out);
        mac_samples += chunk;
        if now >= warm_up {
            if warm_up_stats.is_none() {
                warm_up_stats = Some((
                    jitter_buffer.stats().underruns,
                    reader.stats().concealed_frames,
                ));
            }
            let mut worst = result.max_step;
            let mut last = previous;
            for &sample in &out {
                let step = (sample - last).abs();
                if step > worst {
                    worst = step;
                }
                last = sample;
            }
            result.max_step = worst;
            previous = last;
            let (depth, target) = jitter_buffer.playout_depth();
            result.min_depth = result.min_depth.min(depth);
            result.max_depth = result.max_depth.max(depth);
            result.max_target = result.max_target.max(target);
            fill_sum += depth as f64;
            fill_count += 1;
        } else {
            previous = out[chunk - 1];
        }
    }
    result.jitter = jitter_buffer.stats();
    result.reader = reader.stats();
    result.mean_fill_frames = if fill_count > 0 {
        fill_sum / fill_count as f64
    } else {
        0.0
    };
    result.mean_delay = if delay_count > 0 {
        delay_sum / delay_count as f64
    } else {
        0.0
    };
    let (underruns, concealed) = warm_up_stats.unwrap_or((0, 0));
    result.underruns_after_warm_up = result.jitter.underruns - underruns;
    result.concealed_after_warm_up = result.reader.concealed_frames - concealed;
    result
}

fn describe(result: &MicPipelineResult, label: &str) -> String {
    let latency_ms = (result.mean_fill_frames + 0.5) * 10.0 + result.mean_delay * 1000.0;
    format!(
        "{label}: target<={} ms, depth {}...{} frames, latency~{} ms (buffer + network), underruns={}, \
         lost={}, recovered={}, concealed={}, dropped={}, inserted={}, maxStep={:.4}",
        result.max_target * 10,
        result.min_depth,
        result.max_depth,
        latency_ms.round() as i64,
        result.underruns_after_warm_up,
        result.jitter.lost,
        result.jitter.recovered,
        result.concealed_after_warm_up,
        result.reader.samples_dropped,
        result.reader.samples_inserted,
        result.max_step,
    )
}

// MARK: - MicJitterTests

/// "LAN jitter (1–9 ms, 1 % spikes of +25 ms, 1 % loss): small target, no
/// dropouts" — without the Opus codec (fixed 50 B payloads, stub decoder).
#[test]
fn jitter_lan() {
    let result = run_mic_pipeline(
        60.0,
        30.0,
        AudioCodec::Opus,
        StreamProfile::Lan,
        0x51C1_0001,
        |random, _| {
            if random.unit() < 0.01 {
                return None;
            }
            let mut delay = 0.001 + random.uniform(0.0, 0.008);
            if random.unit() < 0.01 {
                delay += 0.025;
            }
            Some(delay)
        },
    );
    println!("{}", describe(&result, "mic LAN"));
    assert!(result.max_target <= 6); // <= 60 ms
    assert_eq!(result.underruns_after_warm_up, 0);
    assert_eq!(result.jitter.lost, 0); // the copies recover isolated losses
    assert!(result.jitter.recovered > 0);
    assert_eq!(result.jitter.overflow_dropped, 0);
}

/// "Cellular-like jitter (40 ms + long tail, 2 % loss, 150 ms stalls): WAN
/// profile rides it out" — without the Opus codec (fixed 40 B payloads).
#[test]
fn jitter_cellular() {
    let mut stall_until = 0.0;
    let result = run_mic_pipeline(
        60.0,
        -50.0,
        AudioCodec::Opus,
        StreamProfile::Wan,
        0x51C1_0002,
        |random, send_time| {
            if random.unit() < 0.02 {
                return None;
            }
            if send_time >= stall_until && random.unit() < 0.004 {
                // ~ every 5 s
                stall_until = send_time + 0.15;
            }
            let mut delay = 0.040 + 0.150f64.min(-0.015 * random.unit().max(1e-9).ln());
            if send_time < stall_until {
                delay += stall_until - send_time;
            }
            Some(delay)
        },
    );
    println!("{}", describe(&result, "mic cellular"));
    assert!(result.max_target <= 30); // <= 300 ms
    assert!(result.underruns_after_warm_up <= 6); // <= 6 per minute
    assert!((result.jitter.lost as f64) / (result.jitter.played.max(1) as f64) < 0.005);
    assert_eq!(result.jitter.overflow_dropped, 0);
}

/// "Clock drift ±200 ppm for 30 min: fill stays bounded, no dropouts, no
/// discontinuity" (PCM16, so the real decode path).
fn drift(ppm: f64) {
    let result = run_mic_pipeline(
        1800.0,
        ppm,
        AudioCodec::Pcm16,
        StreamProfile::Lan,
        0x51C1_0003,
        |random, _| Some(0.002 + random.uniform(0.0, 0.003)),
    );
    println!(
        "{}",
        describe(&result, &format!("mic drift {} ppm", ppm as i64))
    );
    // 200 ppm of 30 min at 48 kHz = 17 280 samples to absorb.
    let expected = ppm.abs() * 1e-6 * 48_000.0 * 1800.0;
    let corrections = if ppm > 0.0 {
        result.reader.samples_dropped
    } else {
        result.reader.samples_inserted
    } as f64;
    assert!(
        corrections > expected * 0.9 && corrections < expected * 1.1,
        "corrections {corrections}"
    );
    assert_eq!(result.underruns_after_warm_up, 0);
    assert_eq!(result.concealed_after_warm_up, 0);
    assert_eq!(result.jitter.overflow_dropped, 0);
    assert!(result.max_depth - result.min_depth <= 4);
    assert!(result.max_depth <= result.max_target + 3);
    assert!(result.max_step <= sine_max_step(440.0) * 1.25);
}

#[test]
fn drift_plus_200_ppm() {
    drift(200.0);
}

#[test]
fn drift_minus_200_ppm() {
    drift(-200.0);
}

// MARK: - MicFrameReaderTests

/// "Start fades in, fadeOut fades to silence, reset starts over silent"
#[test]
fn reader_fades() {
    let jitter_buffer = JitterBuffer::new(JitterBufferConfig::mic(StreamProfile::Lan));
    let mut reader = MicFrameReader::new(
        |payload: &mut [u8], skipped: &mut [u8]| jitter_buffer.pop_into(payload, skipped),
        || jitter_buffer.playout_depth(),
        None,
    );
    let frame = |sequence: u32| {
        let mut data = vec![0u8; 960];
        for i in 0..480 {
            let phase = 2.0 * std::f64::consts::PI * 440.0 * (sequence as usize * 480 + i) as f64
                / 48_000.0;
            let value = (0.5 * 32767.0 * phase.sin()) as i16;
            data[i * 2..i * 2 + 2].copy_from_slice(&value.to_le_bytes());
        }
        let flags = if sequence == 0 {
            AudioPacketFlags::DISCONTINUITY
        } else {
            AudioPacketFlags::NONE
        };
        AudioPacket::new(AudioCodec::Pcm16, sequence, sequence as u64 * 480, data).with_flags(flags)
    };
    let mut out = vec![0f32; 480];
    let mut all: Vec<f32> = Vec::new();
    for sequence in 0u32..60 {
        jitter_buffer.insert(&frame(sequence), sequence as f64 * 0.01);
        reader.read(&mut out);
        all.extend_from_slice(&out);
    }
    let worst = all
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0f32, f32::max);
    assert!(worst <= sine_max_step(440.0) * 1.25);
    assert!(all[all.len() - 480..].iter().any(|v| v.abs() > 0.3));
    reader.set_fade_out(true);
    reader.read(&mut out);
    assert!(out[out.len() - 200..].iter().all(|&v| v == 0.0));
    let fade_step = out
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0f32, f32::max);
    assert!(fade_step <= sine_max_step(440.0) * 1.25);
    reader.set_fade_out(false);
    reader.request_reset();
    jitter_buffer.reset();
    reader.read(&mut out);
    assert!(out.iter().all(|&v| v == 0.0));
}

// MARK: - Golden vectors (bytes derived by hand from Swift `MicDatagram.encoded()`)

/// LAN Opus, muted, one primary (seq 259, sampleTime 259 × 480) and one copy.
const GOLDEN_LAN_OPUS: [u8; 35] = [
    0x4D, 0x41, 0x42, 0x41, // magic "MABA"
    0x05, // version
    0x01, // stream id
    0x01, // codec opus
    0x02, // flags muted, primary count 1, LAN
    0x00, 0x00, 0x01, 0x03, // sequence 259
    0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xE5, 0xA0, // sampleTime 124320
    0x01, 0xE0, // samples per frame 480
    0x02, // entry count
    0x00, // reserved
    0x00, 0x00, 0x03, 0xAA, 0xBB, 0xCC, // offset 0, length 3
    0x01, 0x00, 0x02, 0x11, 0x22, // offset 1, length 2
];

#[test]
fn golden_lan_opus_datagram() {
    let datagram = MicDatagram::new(
        AudioCodec::Opus,
        MicDatagramFlags::MUTED,
        259,
        259 * 480,
        vec![
            DatagramEntry::new(0, vec![0xAA, 0xBB, 0xCC]),
            DatagramEntry::new(1, vec![0x11, 0x22]),
        ],
    );
    assert_eq!(datagram.encoded(), GOLDEN_LAN_OPUS);
    assert_eq!(MicDatagram::decode(&GOLDEN_LAN_OPUS), Ok(datagram));
}

/// WAN Opus with a discontinuity: two primaries, one copy, a sampleTime
/// above 2^32 and every header bit field in use.
const GOLDEN_WAN_OPUS: [u8; 37] = [
    0x4D, 0x41, 0x42, 0x41, 0x05, 0x01, 0x01, //
    0x91, // discontinuity | (2 - 1) << 4 | WAN
    0x01, 0x02, 0x03, 0x04, // sequence
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0xE0, // sampleTime 0x1_0000_01E0
    0x01, 0xE0, 0x03, 0x00, //
    0x00, 0x00, 0x01, 0xA1, //
    0x01, 0x00, 0x02, 0xB1, 0xB2, //
    0x03, 0x00, 0x01, 0xC1,
];

#[test]
fn golden_wan_opus_datagram() {
    let datagram = MicDatagram {
        codec: AudioCodec::Opus,
        flags: MicDatagramFlags::DISCONTINUITY,
        sequence: 0x0102_0304,
        sample_time: 0x1_0000_01E0,
        samples_per_frame: 480,
        primary_count: 2,
        profile: StreamProfile::Wan,
        entries: vec![
            DatagramEntry::new(0, vec![0xA1]),
            DatagramEntry::new(1, vec![0xB1, 0xB2]),
            DatagramEntry::new(3, vec![0xC1]),
        ],
    };
    assert_eq!(datagram.encoded(), GOLDEN_WAN_OPUS);
    assert_eq!(MicDatagram::decode(&GOLDEN_WAN_OPUS), Ok(datagram.clone()));
    let packets = datagram.packets();
    let summary: Vec<(u32, u64, bool, bool)> = packets
        .iter()
        .map(|p| {
            (
                p.sequence,
                p.sample_time,
                p.is_redundant,
                p.flags.contains(AudioPacketFlags::DISCONTINUITY),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (0x0102_0303, 0x1_0000_0000, false, true),
            (0x0102_0304, 0x1_0000_01E0, false, false),
            (0x0102_0301, 0x0_FFFF_FC40, true, false),
        ]
    );
}

/// PCM16 with a discontinuity, one short entry.
const GOLDEN_PCM: [u8; 31] = [
    0x4D, 0x41, 0x42, 0x41, 0x05, 0x01, //
    0x00, // codec pcm16
    0x01, // discontinuity, primary count 1, LAN
    0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x01, 0xE0, 0x01, 0x00, //
    0x00, 0x00, 0x04, 0x00, 0x80, 0xFF, 0x7F,
];

#[test]
fn golden_pcm_datagram() {
    let datagram = MicDatagram::new(
        AudioCodec::Pcm16,
        MicDatagramFlags::DISCONTINUITY,
        0,
        0,
        vec![DatagramEntry::new(0, vec![0x00, 0x80, 0xFF, 0x7F])],
    );
    assert_eq!(datagram.encoded(), GOLDEN_PCM);
    assert_eq!(MicDatagram::decode(&GOLDEN_PCM), Ok(datagram));
}

/// A full-size PCM16 datagram as the packer sends it (frame 5, 960 B).
#[test]
fn golden_pcm_packer_datagram() {
    const HEADER: [u8; 27] = [
        0x4D, 0x41, 0x42, 0x41, 0x05, 0x01, 0x00, 0x00, //
        0x00, 0x00, 0x00, 0x05, // sequence 5
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x60, // sampleTime 2400
        0x01, 0xE0, 0x01, 0x00, //
        0x00, 0x03, 0xC0, // offset 0, length 960
    ];
    let mut packer = MicPacker::new();
    let frame = mic_frame(5, AudioCodec::Pcm16, 960, AudioPacketFlags::NONE);
    let mut expected = HEADER.to_vec();
    expected.extend_from_slice(&frame.payload);
    assert_eq!(packer.pack(frame, false), vec![expected]);
}

/// The LAN packer's first and third datagrams for 2-byte Opus frames.
#[test]
fn golden_lan_packer_datagrams() {
    let mut packer = MicPacker::new();
    let frame = |s: u32, flags| {
        AudioPacket::new(
            AudioCodec::Opus,
            s,
            s as u64 * 480,
            vec![s as u8, s as u8 + 0x10],
        )
        .with_flags(flags)
    };
    let first = packer.pack(frame(0, AudioPacketFlags::DISCONTINUITY), false);
    assert_eq!(
        first,
        vec![vec![
            0x4D, 0x41, 0x42, 0x41, 0x05, 0x01, 0x01, 0x01, //
            0x00, 0x00, 0x00, 0x00, //
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0x01, 0xE0, 0x01, 0x00, //
            0x00, 0x00, 0x02, 0x00, 0x10,
        ]]
    );
    packer.pack(frame(1, AudioPacketFlags::NONE), false);
    let third = packer.pack(frame(2, AudioPacketFlags::NONE), false);
    assert_eq!(
        third,
        vec![vec![
            0x4D, 0x41, 0x42, 0x41, 0x05, 0x01, 0x01, 0x00, //
            0x00, 0x00, 0x00, 0x02, //
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xC0, // sampleTime 960
            0x01, 0xE0, 0x03, 0x00, //
            0x00, 0x00, 0x02, 0x02, 0x12, // primary
            0x01, 0x00, 0x02, 0x01, 0x11, // copy of frame 1
            0x02, 0x00, 0x02, 0x00, 0x10, // copy of frame 0
        ]]
    );
}
