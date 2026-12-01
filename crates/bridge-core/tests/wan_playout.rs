//! Port of Swift `WANPlayoutTests.swift` (`WANPlayoutTests` and
//! `InternetLadderTests`): real Opus encoding (5 ms LAN and 20 ms WAN with
//! low-rate copies), the packer per profile, a network, the jitter buffer
//! retuned per datagram profile and the playout reader with libopus.

mod support;

use bridge_core::sim::{max_step, sine_max_step, SLOT_SAMPLES};
use bridge_core::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketFlags, ConcealmentStats, JitterBuffer,
    JitterBufferStats, JitterLatencyMode, PcmFrameReader, PlayoutSlot, PlayoutStream, RedundancyPacker,
    StreamProfile,
};
use bridge_proto::control::{ControlMessage, ControlProtocol, ControlProtocolError, SourceStatus};
use bridge_proto::quality::{
    InternetQuality, ProfileFollower, StreamDataRate, StreamEncoding, StreamPath, StreamProfileExt, StreamQuality,
};
use support::stream_encoder::StreamFrameEncoder;
use support::OpusPlayoutDecoder;

// MARK: - Harness: encoder → packer (per-frame profile) → network → JitterBuffer (retuned per profile) → reader

fn sine(frames: usize, frequency: f64, amplitude: f64) -> Vec<f32> {
    let mut signal = vec![0f32; frames * SLOT_SAMPLES];
    for n in 0..frames * AudioFormat::SAMPLES_PER_FRAME {
        let value =
            (amplitude * (2.0 * std::f64::consts::PI * frequency * n as f64 / AudioFormat::SAMPLE_RATE).sin()) as f32;
        signal[2 * n] = value;
        signal[2 * n + 1] = value;
    }
    signal
}

/// Deterministic generator of the Swift tests (`LCG`).
struct Lcg {
    state: u64,
}

impl Lcg {
    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        self.state = self.state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        low + (self.state >> 11) as f64 * f64::from_bits(0x3CA0_0000_0000_0000) * (high - low)
    }
}

/// Music-like test signal: three partials with slow amplitude modulation and
/// a little noise, so Opus PLC cannot simply continue a steady tone.
fn music(frames: usize) -> Vec<f32> {
    let mut signal = vec![0f32; frames * SLOT_SAMPLES];
    let mut random = Lcg { state: 0x5EED };
    let pi = std::f64::consts::PI;
    for n in 0..frames * AudioFormat::SAMPLES_PER_FRAME {
        let t = n as f64 / AudioFormat::SAMPLE_RATE;
        let envelope = 0.6 + 0.4 * (2.0 * pi * 3.0 * t).sin();
        let tone = 0.22 * (2.0 * pi * 330.0 * t).sin()
            + 0.15 * (2.0 * pi * 495.0 * t + 1.0).sin()
            + 0.08 * (2.0 * pi * 1320.0 * t * (1.0 + 0.01 * (2.0 * pi * 0.7 * t).sin())).sin();
        let left = (envelope * tone + random.uniform(-0.02, 0.02)) as f32;
        signal[2 * n] = left;
        signal[2 * n + 1] = left * 0.9;
    }
    signal
}

struct Sent {
    bytes: Vec<u8>,
    send_time: f64,
    profile: StreamProfile,
}

/// Encodes `frames` 5 ms frames, switching profile (and so the encoding) as
/// `profile(frame)` says, the way the sender does.
fn send(
    signal: &[f32],
    frames: usize,
    lan: StreamQuality,
    internet: InternetQuality,
    profile: impl Fn(usize) -> StreamProfile,
) -> Vec<Sent> {
    let mut encoder = StreamFrameEncoder::new();
    let mut packer = RedundancyPacker::default();
    let mut sent = Vec::new();
    for frame in 0..frames {
        let now = frame as f64 * AudioFormat::FRAME_DURATION;
        let wanted = profile(frame);
        let mut packets = Vec::new();
        encoder.encode(
            &signal[frame * SLOT_SAMPLES..(frame + 1) * SLOT_SAMPLES],
            1.0,
            wanted.encoding(lan, internet),
            if frame == 0 { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE },
            frame as u32,
            (frame * AudioFormat::SAMPLES_PER_FRAME) as u64,
            &mut |packet| packets.push(packet),
        );
        for packet in packets {
            let mut datagrams = packer.set_profile(wanted);
            datagrams.extend(packer.pack(packet));
            for bytes in datagrams {
                sent.push(Sent { bytes, send_time: now, profile: wanted });
            }
        }
    }
    sent
}

fn send_default(signal: &[f32], frames: usize, profile: impl Fn(usize) -> StreamProfile) -> Vec<Sent> {
    send(signal, frames, StreamQuality::Opus192, InternetQuality::Standard, profile)
}

/// The same datagram without its redundant entries (what plain Opus PLC
/// would have to cover).
fn stripping_copies(data: &[u8]) -> Option<Vec<u8>> {
    let mut datagram = AudioDatagram::decode(data).ok()?;
    let primaries = datagram.primary_count;
    datagram.entries.retain(|e| (e.offset as usize) < primaries);
    if datagram.entries.is_empty() {
        None
    } else {
        Some(datagram.encoded())
    }
}

struct PlayResult {
    output: Vec<f32>,
    jitter: JitterBufferStats,
    reader: ConcealmentStats,
    warm_jitter: JitterBufferStats,
    warm_reader: ConcealmentStats,
    retunes: usize,
    max_target_ms: usize,
    stream: Option<PlayoutStream>,
}

/// Plays `arrivals` one slot per 5 ms; the buffer follows each datagram's
/// profile mark (as the receiver does).
fn play(arrivals: &[(Vec<u8>, f64)], ticks: usize, mode: JitterLatencyMode, warm_up_ticks: usize) -> PlayResult {
    let buffer = JitterBuffer::new(StreamProfile::Lan.jitter_config(mode));
    let mut reader =
        PcmFrameReader::new(|p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s), OpusPlayoutDecoder::boxed());
    let mut sorted: Vec<&(Vec<u8>, f64)> = arrivals.iter().collect();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut next = 0;
    let mut follower = ProfileFollower::new();
    let mut retunes = 0;
    let mut max_target = 0;
    let mut warm = (JitterBufferStats::default(), ConcealmentStats::default());
    let mut output = vec![0f32; ticks * SLOT_SAMPLES];
    for tick in 0..ticks {
        let now = tick as f64 * AudioFormat::FRAME_DURATION;
        while next < sorted.len() && sorted[next].1 <= now {
            if let Ok(datagram) = AudioDatagram::decode(&sorted[next].0) {
                if let Some(profile) = follower.observe(datagram.profile, datagram.sequence) {
                    buffer.retune(profile.jitter_config(mode));
                    retunes += 1;
                }
                for packet in datagram.packets() {
                    buffer.insert(&packet, sorted[next].1);
                }
            }
            next += 1;
        }
        if tick == warm_up_ticks {
            warm = (buffer.stats(), reader.stats());
        }
        if tick >= warm_up_ticks {
            max_target = max_target.max(buffer.stats().target_frames);
        }
        reader.read(&mut output[tick * SLOT_SAMPLES..(tick + 1) * SLOT_SAMPLES]);
    }
    PlayResult {
        output,
        jitter: buffer.stats(),
        reader: reader.stats(),
        warm_jitter: warm.0,
        warm_reader: warm.1,
        retunes,
        max_target_ms: max_target * AudioFormat::FRAME_DURATION_MS,
        stream: reader.stream(),
    }
}

/// Crackle threshold for a 1 kHz tone played (partly) from 24 kbit/s
/// copies: a click is a step beyond 1.25 × the slope of a sine at the
/// output's actual peak.
fn tone_step_limit(output: &[f32]) -> f32 {
    let peak = output.iter().fold(0f32, |m, v| m.max(v.abs()));
    sine_max_step(1000.0, peak.max(0.5) as f64) * 1.25
}

/// Error energy of `output` against `reference` over `range`, relative to
/// the reference energy.
fn relative_error(output: &[f32], reference: &[f32], range: std::ops::Range<usize>) -> f64 {
    let mut error = 0.0;
    let mut energy = 0.0;
    for i in range {
        let d = (output[i] - reference[i]) as f64;
        error += d * d;
        energy += reference[i] as f64 * reference[i] as f64;
    }
    error / energy.max(1e-12)
}

fn arrivals_of(sent: &[Sent], delay: f64) -> Vec<(Vec<u8>, f64)> {
    sent.iter().map(|s| (s.bytes.clone(), s.send_time + delay)).collect()
}

// MARK: - WANPlayoutTests

/// Swift: "LAN ↔ WAN switch mid-stream (5 ms Opus 192 ↔ 20 ms Opus 96 + copies): no click, nothing lost"
#[test]
fn profile_switch_is_smooth() {
    let frames = 3600;
    let signal = sine(frames + 50, 1000.0, 0.5);
    // Switch points off the 20 ms grid too (1202).
    let sent = send_default(&signal, frames, |f| {
        if (1202..2401).contains(&f) {
            StreamProfile::Wan
        } else {
            StreamProfile::Lan
        }
    });
    let mut random = Lcg { state: 0xA11CE };
    let arrivals: Vec<_> =
        sent.iter().map(|s| (s.bytes.clone(), s.send_time + 0.002 + random.uniform(0.0, 0.002))).collect();
    let result = play(&arrivals, frames, JitterLatencyMode::Balanced, 0);
    let step = max_step(&result.output[SLOT_SAMPLES * 20..]);
    println!(
        "LAN↔WAN switch: retunes={} lost={} concealed={} trimmed={} crossfades={} maxStep={step:.4} sine={:.4}",
        result.retunes,
        result.jitter.lost,
        result.reader.concealed_frames,
        result.jitter.trimmed,
        result.reader.crossfades,
        sine_max_step(1000.0, 0.5)
    );
    assert_eq!(result.retunes, 2);
    assert_eq!(result.jitter.lost, 0);
    assert_eq!(result.jitter.overflow_dropped, 0);
    assert_eq!(result.reader.decode_errors, 0);
    assert_eq!(result.reader.concealed_frames, 0);
    assert!(step <= sine_max_step(1000.0, 0.5) * 1.25);
}

/// Swift: "Path change LAN → tailnet (+40 ms delay, 3 s outage) and back: fades only, below the crackle threshold"
#[test]
fn failover_switch_is_smooth() {
    let frames = 4000;
    let signal = sine(frames + 50, 1000.0, 0.5);
    // 0–6 s LAN; 6–9 s outage; 9–14 s tailnet; then LAN again (make-before-break).
    let sent = send_default(&signal, frames, |f| {
        if (1800..2800).contains(&f) {
            StreamProfile::Wan
        } else {
            StreamProfile::Lan
        }
    });
    let mut random = Lcg { state: 0xFA11 };
    let mut arrivals = Vec::new();
    for datagram in &sent {
        let t = datagram.send_time;
        if (6.0..9.0).contains(&t) {
            continue; // nothing gets through
        }
        let delay = if datagram.profile == StreamProfile::Wan {
            0.040 + random.uniform(0.0, 0.015)
        } else {
            0.002 + random.uniform(0.0, 0.002)
        };
        arrivals.push((datagram.bytes.clone(), t + delay));
    }
    let result = play(&arrivals, frames, JitterLatencyMode::Balanced, 0);
    let step = max_step(&result.output[SLOT_SAMPLES * 20..]);
    println!(
        "failover LAN→WAN→LAN: retunes={} lost={} rebuffers={} concealed={} fadeOuts={} trimmed={} maxStep={step:.4}",
        result.retunes,
        result.jitter.lost,
        result.jitter.rebuffers,
        result.reader.concealed_frames,
        result.reader.fade_outs,
        result.jitter.trimmed
    );
    assert_eq!(result.retunes, 2);
    assert_eq!(result.reader.decode_errors, 0);
    assert!(step <= sine_max_step(1000.0, 0.5) * 1.25);
    assert!(result.reader.fade_outs >= 1);
}

/// Swift: "Cellular replay: 30–80 ms jitter, 150–400 ms bursts every ~20 s, 2 % loss (WAN, 20 ms Opus 96 + 2 × 24 k copies)"
#[test]
fn cellular_replay() {
    let seconds = 150.0;
    let frames = (seconds / AudioFormat::FRAME_DURATION) as usize;
    let warm_up_seconds = 30.0;
    let warm_up_ticks = (warm_up_seconds / AudioFormat::FRAME_DURATION) as usize;
    let mut random = Lcg { state: 0xCE11_0001 };
    let mut bursts = Vec::new();
    let mut t = random.uniform(8.0, 14.0);
    while t < seconds {
        bursts.push((t, t + random.uniform(0.150, 0.400)));
        t += random.uniform(16.0, 24.0);
    }
    let signal = sine(frames + 50, 1000.0, 0.5);
    let sent = send(&signal, frames, StreamQuality::Opus192, InternetQuality::Standard, |_| StreamProfile::Wan);
    let mut arrivals = Vec::new();
    let mut dropped = 0;
    // The jitter amplitude itself wanders between 30 and 80 ms (5 s steps).
    let mut amplitude = 0.030;
    let mut next_amplitude_change = 0.0;
    for datagram in &sent {
        if datagram.send_time >= next_amplitude_change {
            amplitude = random.uniform(0.030, 0.080);
            next_amplitude_change += 5.0;
        }
        if random.uniform(0.0, 1.0) < 0.02 {
            dropped += 1;
            continue;
        }
        let mut arrival = datagram.send_time + 0.045 + random.uniform(0.0, amplitude);
        if let Some(&(_, end)) =
            bursts.iter().find(|&&(start, end)| start <= datagram.send_time && datagram.send_time < end)
        {
            arrival = arrival.max(end + 0.045 + random.uniform(0.0, 0.005));
        }
        arrivals.push((datagram.bytes.clone(), arrival));
    }
    let result = play(&arrivals, frames, JitterLatencyMode::Balanced, warm_up_ticks);
    let jitter = &result.jitter;
    let reader = &result.reader;
    let warm_bursts = bursts.iter().filter(|b| b.0 >= warm_up_seconds).count();
    let underruns = jitter.underruns - result.warm_jitter.underruns;
    let concealed = reader.concealed_frames - result.warm_reader.concealed_frames;
    let lost = jitter.lost - result.warm_jitter.lost;
    let recovered = jitter.recovered - result.warm_jitter.recovered;
    let low_rate = jitter.low_rate_recovered - result.warm_jitter.low_rate_recovered;
    let tail = &result.output[warm_up_ticks * SLOT_SAMPLES..];
    let step = max_step(tail);
    let limit = tone_step_limit(tail);
    let wire_bytes: usize = sent
        .iter()
        .map(|s| s.bytes.len() + StreamDataRate::overhead_per_datagram(StreamPath::TailscaleDirect))
        .sum();
    let megabytes_per_hour = wire_bytes as f64 / seconds * 3600.0 / 1_000_000.0;
    println!(
        "cellular replay: {} bursts ({warm_bursts} after warm-up), {dropped} of {} dropped: underruns={underruns}, \
         concealed={concealed}, lost={lost}, recovered={recovered} (low-rate {low_rate}), target={} ms (max {} ms), \
         maxStep={step:.4} (limit {limit:.4}), data={megabytes_per_hour:.0} MB/h",
        bursts.len(),
        sent.len(),
        jitter.target_frames * AudioFormat::FRAME_DURATION_MS,
        result.max_target_ms
    );
    assert_eq!(reader.decode_errors, 0);
    // Each frame rides in three datagrams; a lost 20 ms frame is 4 slots.
    assert!(lost <= 8);
    assert!(recovered > 100);
    assert_eq!(low_rate, recovered);
    assert!(underruns <= warm_bursts);
    assert!(concealed <= warm_bursts * AudioFormat::frames(250.0));
    assert!(step <= limit);
    assert!(jitter.target_frames * AudioFormat::FRAME_DURATION_MS >= 140);
    assert!(result.max_target_ms <= 600);
    assert!(megabytes_per_hour < 90.0);
}

/// Swift: "Low-rate copies recover single losses and 2-loss runs; the primary ↔ copy splice stays below the crackle threshold"
#[test]
fn low_rate_copies_recover_losses() {
    let frames = 2400; // 12 s
    let signal = sine(frames + 50, 1000.0, 0.5);
    let sent = send_default(&signal, frames, |_| StreamProfile::Wan);
    // Lose single datagrams and 2-datagram runs, alternating every ~0.5 s.
    let mut arrivals = Vec::new();
    let (mut single, mut double) = (0, 0);
    let mut index = 0;
    while index < sent.len() {
        if index >= 30 && index % 25 == 0 {
            let run = if (index / 25) % 2 == 0 { 1 } else { 2 };
            if run == 1 {
                single += 1;
            } else {
                double += 1;
            }
            index += run;
            continue;
        }
        arrivals.push((sent[index].bytes.clone(), sent[index].send_time + 0.030));
        index += 1;
    }
    let result = play(&arrivals, frames, JitterLatencyMode::Balanced, 0);
    let tail = &result.output[SLOT_SAMPLES * 60..];
    let step = max_step(tail);
    let limit = tone_step_limit(tail);
    println!(
        "low-rate copies: {single} single + {double} double losses: lost={} recovered={} (low-rate {}), \
         concealed={}, maxStep={step:.4} (limit {limit:.4})",
        result.jitter.lost, result.jitter.recovered, result.jitter.low_rate_recovered, result.reader.concealed_frames
    );
    assert_eq!(result.jitter.lost, 0);
    assert_eq!(result.reader.concealed_frames, 0);
    assert_eq!(result.reader.decode_errors, 0);
    assert_eq!(result.jitter.low_rate_recovered, 4 * (single + 2 * double));
    assert_eq!(result.jitter.recovered, result.jitter.low_rate_recovered);
    assert!(step <= limit);
    // The copies sit within 2.5 dB of the tone (no level jump).
    assert!(limit <= sine_max_step(1000.0, 0.5 * 1.33) * 1.25);
    // The stream readout shows the primaries, not the copies.
    let stream = result.stream.unwrap();
    assert_eq!(
        StreamQuality::receiver_description(stream.codec, stream.payload_bytes, stream.frame_slots),
        "Opus 96 kbit/s · 20 ms"
    );
}

/// Swift: "Low-rate copies beat plain Opus PLC on a lost 20 ms frame (music-like signal)"
#[test]
fn low_rate_copies_beat_plc() {
    let frames = 2400;
    let signal = music(frames + 50);
    let sent = send_default(&signal, frames, |_| StreamProfile::Wan);
    let delay = 0.030;
    let reference = play(&arrivals_of(&sent, delay), frames, JitterLatencyMode::Balanced, 0);
    let lost: Vec<usize> = (30..sent.len() - 3).step_by(20).collect();
    let with_copies: Vec<_> = sent
        .iter()
        .enumerate()
        .filter(|(i, _)| !lost.contains(i))
        .map(|(_, s)| (s.bytes.clone(), s.send_time + delay))
        .collect();
    let plc_only: Vec<_> = sent
        .iter()
        .enumerate()
        .filter(|(i, _)| !lost.contains(i))
        .filter_map(|(_, s)| stripping_copies(&s.bytes).map(|b| (b, s.send_time + delay)))
        .collect();
    let copies = play(&with_copies, frames, JitterLatencyMode::Balanced, 0);
    let plc = play(&plc_only, frames, JitterLatencyMode::Balanced, 0);
    let range = SLOT_SAMPLES * 100..SLOT_SAMPLES * (frames - 40);
    let copy_error = relative_error(&copies.output, &reference.output, range.clone());
    let plc_error = relative_error(&plc.output, &reference.output, range);
    println!(
        "{} lost 20 ms frames: error with 24 k copies {copy_error:.5}, with Opus PLC only {plc_error:.5} \
         (PLC slots {}, copy slots {})",
        lost.len(),
        plc.reader.opus_plc_frames,
        copies.jitter.low_rate_recovered
    );
    assert_eq!(copies.jitter.low_rate_recovered, 4 * lost.len());
    assert!(plc.reader.opus_plc_frames >= 4 * lost.len());
    assert!(copy_error < plc_error);
}

/// Swift: "Opus PLC on 20 ms gaps: a 20 ms frame lost for good (3-datagram run) is concealed by PLC and the next frame joins smoothly"
#[test]
fn plc_on_twenty_millisecond_gaps() {
    let frames = 2400;
    let signal = sine(frames + 50, 1000.0, 0.5);
    let sent = send_default(&signal, frames, |_| StreamProfile::Wan);
    // Three consecutive datagrams: the first one's frame and both its copies
    // are gone; the other two are recovered from later copies.
    let runs = [60, 160, 260, 360];
    let dropped: Vec<usize> = runs.iter().flat_map(|&r| [r, r + 1, r + 2]).collect();
    let arrivals: Vec<_> = sent
        .iter()
        .enumerate()
        .filter(|(i, _)| !dropped.contains(i))
        .map(|(_, s)| (s.bytes.clone(), s.send_time + 0.030))
        .collect();
    let result = play(&arrivals, frames, JitterLatencyMode::Balanced, 0);
    let step = max_step(&result.output[SLOT_SAMPLES * 60..]);
    println!(
        "PLC on 20 ms gaps: lost={} recovered={} opusPlc={} concealments={} fadeOuts={} maxStep={step:.4}",
        result.jitter.lost,
        result.jitter.recovered,
        result.reader.opus_plc_frames,
        result.reader.concealments,
        result.reader.fade_outs
    );
    assert_eq!(result.jitter.lost, 4 * runs.len());
    assert_eq!(result.reader.opus_plc_frames, 4 * runs.len());
    assert_eq!(result.reader.concealments, runs.len());
    assert_eq!(result.reader.fade_outs, 0); // 20 ms of PLC stays at full level
    assert_eq!(result.reader.decode_errors, 0);
    assert_eq!(result.jitter.recovered, 4 * 2 * runs.len());
    assert!(step <= sine_max_step(1000.0, 0.5) * 1.25);
}

// MARK: - InternetLadderTests

/// Swift: "Ladder: datagram sizes and MB/h over Tailscale match the study (101 / 87 / 72 / 65)"
#[test]
fn ladder_sizes_and_rates() {
    let expected = [
        (InternetQuality::High, 473, 101.0),
        (InternetQuality::Standard, 393, 87.0),
        (InternetQuality::Saver, 313, 72.0),
        (InternetQuality::Floor, 273, 65.0),
    ];
    for (rung, bytes, megabytes_per_hour) in expected {
        let estimate =
            StreamDataRate::estimate(&StreamEncoding::wan(rung), StreamProfile::Wan, StreamPath::TailscaleDirect);
        assert_eq!(estimate.datagrams_per_second, 50.0);
        assert_eq!(estimate.largest_datagram, bytes);
        assert!((estimate.megabytes_per_hour() - megabytes_per_hour).abs() < 1.5);
        assert_eq!(rung.expected_megabytes_per_hour(), estimate.megabytes_per_hour().round() as i64);
    }
    assert_eq!(InternetQuality::ALL.len(), expected.len());
    assert_eq!(InternetQuality::default(), InternetQuality::Standard);
}

/// Swift: "Ladder with the real encoder: CBR 20 ms frames, 24 k copies, every datagram of the measured size"
#[test]
fn ladder_with_real_encoder() {
    let frames = 800;
    let mut random = Lcg { state: 0xB0B };
    // Loud noise: CBR must hold the size whatever the content.
    let signal: Vec<f32> = (0..(frames + 4) * SLOT_SAMPLES).map(|_| random.uniform(-0.9, 0.9) as f32).collect();
    for rung in InternetQuality::ALL {
        let sent = send(&signal, frames, StreamQuality::Opus192, rung, |_| StreamProfile::Wan);
        let datagrams: Vec<AudioDatagram> = sent.iter().map(|s| AudioDatagram::decode(&s.bytes).unwrap()).collect();
        let steady = &datagrams[3..];
        let mut sizes: Vec<usize> = steady.iter().map(|d| d.encoded().len()).collect();
        sizes.sort_unstable();
        sizes.dedup();
        let primary = &steady[0].entries[0];
        let copies = &steady[0].entries[1..];
        assert_eq!(sent.len(), frames / 4);
        assert_eq!(sizes.len(), 1, "{rung:?}: sizes {sizes:?}");
        assert!(primary.frame_slots == 4 && !primary.low_rate);
        assert_eq!(primary.payload.len(), rung.quality().opus_bitrate().unwrap() as usize / 8 / 50);
        assert_eq!(copies.iter().map(|c| c.offset).collect::<Vec<_>>(), [4, 8]);
        assert!(copies.iter().all(|c| c.low_rate && c.frame_slots == 4 && c.payload.len() == 60));
        let estimate =
            StreamDataRate::estimate(&StreamEncoding::wan(rung), StreamProfile::Wan, StreamPath::TailscaleDirect);
        assert_eq!(sizes[0], estimate.largest_datagram);
    }
}

/// Swift: "Encoding per profile: LAN keeps the pick at 5 ms; WAN encodes the rung at 20 ms with 24 k copies, never PCM"
#[test]
fn encoding_per_profile() {
    assert_eq!(
        StreamProfile::Lan.encoding(StreamQuality::Pcm, InternetQuality::Saver),
        StreamEncoding::lan(StreamQuality::Pcm)
    );
    assert_eq!(StreamProfile::Lan.encoding(StreamQuality::Opus96, InternetQuality::Saver).frame_slots, 1);
    let wan = StreamProfile::Wan.encoding(StreamQuality::Pcm, InternetQuality::Saver);
    assert!(wan.quality == StreamQuality::Opus64 && wan.frame_slots == 4 && wan.copy_bitrate == Some(24_000));
    assert_eq!(
        StreamProfile::Wan.effective_quality(StreamQuality::Opus192, InternetQuality::High),
        StreamQuality::Opus128
    );
    assert_eq!(
        StreamProfile::Wan.effective_quality(StreamQuality::Opus192, InternetQuality::Floor),
        StreamQuality::Opus48
    );
    assert_eq!(StreamProfile::Lan.quality_note(StreamQuality::Pcm, InternetQuality::Standard), None);
    assert_eq!(
        StreamProfile::Wan.quality_note(StreamQuality::Pcm, InternetQuality::Standard).as_deref(),
        Some("Over the Internet: Standard — Opus 96 kbit/s, ≈ 87 MB/h")
    );
    assert_eq!(
        StreamQuality::LAN_CHOICES,
        [StreamQuality::Opus192, StreamQuality::Opus128, StreamQuality::Opus96, StreamQuality::Pcm]
    );
    assert_eq!(StreamEncoding::wan(InternetQuality::Standard).display_name(), "Opus 96 kbit/s · 20 ms");
    assert_eq!(InternetQuality::Saver.menu_name(), "Saver — Opus 64 kbit/s · ≈ 72 MB/h");
}

/// Swift: "Control v5: setInternetQuality round trip, gated to v5; status carries the Internet quality"
#[test]
fn control_internet_quality() {
    let message = ControlMessage::SetInternetQuality(InternetQuality::Saver);
    assert_eq!(message.required_version(), ControlProtocol::INTERNET_QUALITY_VERSION);
    assert_eq!(
        String::from_utf8(message.payload()).unwrap(),
        r#"{"internetQuality":"saver","type":"setInternetQuality","v":5}"#
    );
    assert_eq!(ControlMessage::decode(&message.payload()).unwrap(), message);
    let old = br#"{"v":4,"type":"setInternetQuality","internetQuality":"saver"}"#;
    assert_eq!(ControlMessage::decode(old), Err(ControlProtocolError::Malformed));
    assert_eq!(ControlMessage::SetQuality(StreamQuality::Opus96).required_version(), 1);
    let mut status = SourceStatus {
        source_id: "S".into(),
        name: "MacBook".into(),
        source_tag: 7,
        driver_installed: true,
        output_is_ours: true,
        streaming_to_you: true,
        streaming_to: Some("iPhone".into()),
        audio_playing: true,
        output_device_name: None,
        volume: 0.5,
        muted: false,
        quality: StreamQuality::Opus192,
        used_by: None,
        problem: None,
        profile: Some(StreamProfile::Wan),
        internet_quality: Some(InternetQuality::Floor),
        ..Default::default()
    };
    let round_trip = ControlMessage::decode(&ControlMessage::Status(status.clone()).payload()).unwrap();
    assert_eq!(round_trip, ControlMessage::Status(status.clone()));
    assert_eq!(status.effective_quality(), StreamQuality::Opus48);
    status.profile = Some(StreamProfile::Lan);
    assert_eq!(status.effective_quality(), StreamQuality::Opus192);
    // A status from an older Mac (no internetQuality) reads as Standard.
    status.profile = Some(StreamProfile::Wan);
    status.internet_quality = None;
    assert_eq!(status.effective_quality(), StreamQuality::Opus96);
}

/// Swift: "Jitter buffer: a 20 ms frame fills four slots; a late primary replaces its low-rate copy's payload"
#[test]
fn twenty_millisecond_slots() {
    let buffer = JitterBuffer::new(StreamProfile::Wan.jitter_config(JitterLatencyMode::Low));
    let frame = |sequence: u32, copy: bool, byte: u8| AudioPacket {
        codec: AudioCodec::Opus,
        flags: AudioPacketFlags::NONE,
        sequence,
        sample_time: sequence as u64 * 240,
        payload: vec![byte; if copy { 60 } else { 240 }],
        is_redundant: copy,
        frame_slots: 4,
        copy_payload: None,
        is_low_rate_copy: copy,
    };
    for group in (0..15u32).filter(|&g| g != 3) {
        buffer.insert(&frame(group * 4, false, group as u8), group as f64 * 0.02);
    }
    // Frame 12 (group 3): its copy arrives first, then the primary.
    buffer.insert(&frame(12, true, 0xC0), 0.9);
    buffer.insert(&frame(12, false, 3), 0.91);
    assert_eq!(buffer.stats().depth_frames, 60);
    let mut parts = Vec::new();
    let mut payload = vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES];
    let mut skipped = vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES];
    for _ in 0..20 {
        if let PlayoutSlot::Frame(played) = buffer.pop_into(&mut payload, &mut skipped) {
            parts.push((played.sequence, played.part, played.frame_slots, played.byte_count));
            if played.sequence == 12 {
                assert_eq!(payload[0], 3);
                assert!(!played.recovered && !played.low_rate_copy);
            }
        }
    }
    assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), (0..20).collect::<Vec<u32>>());
    assert_eq!(parts.iter().map(|p| p.1).collect::<Vec<_>>(), (0..20).map(|i| i % 4).collect::<Vec<usize>>());
    assert!(parts.iter().all(|p| p.2 == 4));
    assert_eq!(
        parts.iter().map(|p| p.3).collect::<Vec<_>>(),
        (0..20).map(|i| if i % 4 == 0 { 240 } else { 0 }).collect::<Vec<usize>>()
    );
    assert_eq!(buffer.stats().recovered, 0);
    assert_eq!(buffer.stats().lost, 0);
}

/// Swift: "A group cut short by a switch or a discontinuity goes out as 5 ms frames, in sequence order"
#[test]
fn group_cut_short() {
    let mut encoder = StreamFrameEncoder::new();
    let signal = sine(20, 1000.0, 0.5);
    let mut packets = Vec::new();
    for frame in 0..14usize {
        // WAN for 0...5 (one group + 2 pending), LAN at 6, WAN again from 7,
        // a new run (discontinuity) at 9.
        let encoding = if frame == 6 {
            StreamEncoding::lan(StreamQuality::Opus128)
        } else {
            StreamEncoding::wan(InternetQuality::Standard)
        };
        encoder.encode(
            &signal[frame * SLOT_SAMPLES..(frame + 1) * SLOT_SAMPLES],
            1.0,
            encoding,
            if frame == 0 || frame == 9 { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE },
            frame as u32,
            (frame * AudioFormat::SAMPLES_PER_FRAME) as u64,
            &mut |packet| packets.push(packet),
        );
    }
    assert_eq!(encoder.pending_frames(), 1); // 13 waits for its group
    assert_eq!(packets.iter().map(|p| p.sequence).collect::<Vec<_>>(), [0, 4, 5, 6, 7, 8, 9]);
    assert_eq!(packets.iter().map(|p| p.frame_slots).collect::<Vec<_>>(), [4, 1, 1, 1, 1, 1, 4]);
    assert_eq!(
        packets.iter().map(|p| p.copy_payload.is_some()).collect::<Vec<_>>(),
        [true, false, false, false, false, false, true]
    );
    let d = AudioPacketFlags::DISCONTINUITY;
    let n = AudioPacketFlags::NONE;
    assert_eq!(packets.iter().map(|p| p.flags).collect::<Vec<_>>(), [d, n, n, n, n, n, d]);
    assert!(packets.iter().all(|p| p.codec == AudioCodec::Opus));
}
