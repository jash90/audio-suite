//! Port of Swift `RedundancyAndCrackleTests.swift`: the sender packer, the
//! network, the jitter buffer and the playout reader together, judged by the
//! crackle metric. The harness lives in `bridge_core::sim` (reusable by the
//! receiver pipeline tests); the lossy-LAN scenario test is at the end.

use bridge_core::sim::{
    max_step, pcm_sine_datagrams, run_pipeline, sine_max_step, LossScenario, PipelineResult, PlayoutMetrics,
    PlayoutThresholds, SplitMix64, SLOT_SAMPLES,
};
use bridge_core::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketFlags, JitterBufferConfig, JitterLatencyMode,
    RedundancyPacker,
};

fn packet(codec: AudioCodec, flags: AudioPacketFlags, sequence: u32, sample_time: u64, payload: Vec<u8>) -> AudioPacket {
    AudioPacket {
        codec,
        flags,
        sequence,
        sample_time,
        payload,
        is_redundant: false,
        frame_slots: 1,
        copy_payload: None,
        is_low_rate_copy: false,
    }
}

// MARK: - Redundancy

/// Swift: "PCM16 frames go out as a primary and a delayed copy, each ≤ 1200 B"
#[test]
fn pcm_packing_stays_below_the_mtu_budget() {
    let datagrams = pcm_sine_datagrams(10, 1000.0);
    assert!(datagrams.iter().all(|d| d.bytes.len() <= AudioFormat::MAX_DATAGRAM_BYTES));
    // Frames 0-2 have no history yet; from frame 3 on: primary + copy.
    assert_eq!(datagrams.len(), 3 + 7 * 2);
    let copy = AudioDatagram::decode(&datagrams[4].bytes).unwrap();
    assert_eq!(copy.entries.iter().map(|e| e.offset).collect::<Vec<_>>(), [3]);
    assert_eq!(copy.flags, AudioPacketFlags::NONE);
    assert_eq!(datagrams[0].bytes.len(), AudioDatagram::HEADER_SIZE + AudioDatagram::ENTRY_HEADER_SIZE + 960);
}

/// Swift: "Compact (Opus-sized) frames carry current + previous frames in one datagram"
#[test]
fn compact_frames_share_one_datagram() {
    let mut packer = RedundancyPacker::with_offsets(&[1, 2, 3], AudioFormat::MAX_DATAGRAM_BYTES);
    let mut last = Vec::new();
    for frame in 0..6u32 {
        last = packer.pack(packet(
            AudioCodec::Opus,
            AudioPacketFlags::NONE,
            frame,
            frame as u64 * AudioFormat::SAMPLES_PER_FRAME as u64,
            vec![0x33; 200],
        ));
    }
    assert_eq!(last.len(), 1);
    let datagram = AudioDatagram::decode(&last[0]).unwrap();
    assert_eq!(datagram.entries.iter().map(|e| e.offset).collect::<Vec<_>>(), [0, 1, 2, 3]);
    assert!(last[0].len() <= AudioFormat::MAX_DATAGRAM_BYTES);
}

/// Swift: "A discontinuity never repeats frames of the previous run"
#[test]
fn discontinuity_clears_history() {
    let mut packer = RedundancyPacker::default();
    for frame in 0..5 {
        packer.pack(packet(AudioCodec::Pcm16, AudioPacketFlags::NONE, frame, 0, vec![0; 960]));
    }
    let restart = packer.pack(packet(AudioCodec::Pcm16, AudioPacketFlags::DISCONTINUITY, 5, 0, vec![0; 960]));
    assert_eq!(restart.len(), 1);
}

/// Swift: "Single losses and loss runs of 2 and 3 datagrams are recovered, duplicates still counted"
#[test]
fn loss_runs_are_recovered() {
    let frames = 200;
    // Primaries of frame 50; 80-81; 120-122 are lost; frame 150's primary is
    // duplicated by the network.
    let lost_primaries = [50, 80, 81, 120, 121, 122];
    let mut arrivals = Vec::new();
    // The sender keeps going past the measured window, so the stream never
    // runs dry inside it.
    for datagram in pcm_sine_datagrams(frames + 100, 1000.0) {
        if datagram.is_primary && lost_primaries.contains(&datagram.frame) {
            continue;
        }
        arrivals.push((datagram.bytes.clone(), datagram.send_time + 0.002));
        if datagram.is_primary && datagram.frame == 150 {
            arrivals.push((datagram.bytes, datagram.send_time + 0.003));
        }
    }
    let result =
        run_pipeline(&arrivals, frames + 20, 0, JitterBufferConfig::latency(JitterLatencyMode::Balanced), None);
    assert_eq!(result.final_stats.recovered, lost_primaries.len());
    assert_eq!(result.final_stats.lost, 0);
    assert_eq!(result.final_stats.duplicates, 1);
    assert!(result.final_stats.played >= frames - 60);
    assert_eq!(result.concealment.concealed_frames, 0);
    // Bit-exact audio: recovered frames are the real frames.
    assert!(max_step(&result.output[SLOT_SAMPLES * 20..SLOT_SAMPLES * frames]) <= sine_max_step(1000.0, 0.5) * 1.01);
}

// MARK: - Crackle metric and the field replay

fn replay(mode: JitterLatencyMode) -> (PipelineResult, PlayoutMetrics, usize) {
    let scenario = LossScenario::field_replay(0xC0FF_EE28);
    let bursts = scenario.schedule().bursts.len();
    let (result, metrics) = scenario.run(JitterBufferConfig::latency(mode));
    (result, metrics, bursts)
}

fn describe(result: &PipelineResult, metrics: &PlayoutMetrics, mode: JitterLatencyMode, bursts: usize) -> String {
    let s = result.stats_after_warm_up();
    format!(
        "replay[{mode:?}] 120 s, {bursts} bursts 100-180 ms + 1% loss, after 20 s warm-up: underruns={}, \
         underrunFrames={}, waitFrames={}, concealedFrames={}, lost={} (both copies lost: {}), recovered={}, \
         trimmed={}, target={} ms (max {} ms), depth={} ms, maxStep={:.4} (sine {:.4})",
        metrics.dropouts,
        s.underrun_frames,
        s.wait_frames,
        metrics.concealed_frames,
        metrics.lost,
        metrics.unrecoverable,
        metrics.recovered,
        s.trimmed,
        result.final_stats.target_frames * AudioFormat::FRAME_DURATION_MS,
        result.max_target_after_warm_up * AudioFormat::FRAME_DURATION_MS,
        result.final_stats.depth_frames * AudioFormat::FRAME_DURATION_MS,
        metrics.max_step,
        metrics.sine_max_step,
    )
}

/// Swift: "Field replay: balanced (default) rides out 100 s of bursty, lossy Wi-Fi without a gap or click"
#[test]
fn field_replay_balanced() {
    let (result, metrics, bursts) = replay(JitterLatencyMode::Balanced);
    println!("{}", describe(&result, &metrics, JitterLatencyMode::Balanced, bursts));
    assert!(metrics.dropouts <= 1);
    // Every frame with a surviving copy plays; only double losses (isolated
    // 5 ms slots) and at most one short underrun (≤ 40 ms) are concealed.
    assert!(metrics.lost <= metrics.unrecoverable);
    assert!(metrics.concealed_frames - metrics.lost <= AudioFormat::frames(40.0));
    assert!(metrics.recovered > 100);
    // The target stays below 250 ms although bursts reach 180 ms.
    assert!(result.final_stats.target_frames * AudioFormat::FRAME_DURATION_MS <= 250);
    assert!(metrics.max_step <= metrics.sine_max_step * 1.2);
    // The same acceptance, as the reusable thresholds.
    metrics.check(&PlayoutThresholds::field_replay()).unwrap();
}

/// Swift: "Field replay: low mode conceals the long bursts smoothly (reported, no click)"
#[test]
fn field_replay_low() {
    let (result, metrics, bursts) = replay(JitterLatencyMode::Low);
    println!("{}", describe(&result, &metrics, JitterLatencyMode::Low, bursts));
    assert!(metrics.max_step <= metrics.sine_max_step * 1.2);
}

/// Swift: "Field replay: safe mode is gap-free too"
#[test]
fn field_replay_safe() {
    let (result, metrics, bursts) = replay(JitterLatencyMode::Safe);
    println!("{}", describe(&result, &metrics, JitterLatencyMode::Safe, bursts));
    assert!(metrics.dropouts <= 1);
    assert!(metrics.max_step <= metrics.sine_max_step * 1.2);
}

/// Swift: "Crackle metric: losses, underruns, trims and overflow never step beyond the sine's own slope"
/// (arguments 1000, 440 and 2500 Hz)
#[test]
fn crackle_metric() {
    for frequency in [1000.0, 440.0, 2500.0] {
        // A hostile schedule through the real jitter buffer and reader:
        // isolated losses (both copies), a 60 ms and a 250 ms stall, and a
        // 300 ms delay spike that later gets trimmed back.
        let frames = 2400; // 12 s
        let mut random = SplitMix64::new(0xC1AC_C1E5);
        let lost_frames = [300, 301, 700, 1500, 1501, 1502, 1503];
        let mut arrivals = Vec::new();
        for datagram in pcm_sine_datagrams(frames, frequency) {
            if lost_frames.contains(&(if datagram.is_primary { datagram.frame } else { datagram.frame - 3 })) {
                continue;
            }
            let mut arrival = datagram.send_time + random.uniform(0.001, 0.004);
            let t = datagram.send_time;
            if (4.0..4.06).contains(&t) {
                arrival = 4.06;
            }
            if (6.0..6.25).contains(&t) {
                arrival = 6.25;
            }
            if (9.0..9.3).contains(&t) {
                arrival = 9.3;
            }
            arrivals.push((datagram.bytes, arrival));
        }
        let config = JitterBufferConfig {
            delay_window_seconds: 1.0, // let the target fall so trims happen
            target_fall_hold_seconds: 0.5,
            ..JitterBufferConfig::latency(JitterLatencyMode::Low)
        };
        let result = run_pipeline(&arrivals, frames + 100, 0, config, None);
        let step = max_step(&result.output[SLOT_SAMPLES..]);
        println!(
            "crackle[{frequency} Hz]: maxStep={step:.4} sine={:.4}, lost={}, underruns={}, trimmed={}, \
             overflowDropped={}, conceal={:?}",
            sine_max_step(frequency, 0.5),
            result.final_stats.lost,
            result.final_stats.underruns,
            result.final_stats.trimmed,
            result.final_stats.overflow_dropped,
            result.concealment
        );
        assert!(result.final_stats.lost > 0);
        assert!(result.final_stats.underruns >= 2);
        assert!(result.final_stats.trimmed > 0);
        assert!(step <= sine_max_step(frequency, 0.5) * 1.25, "{frequency} Hz");
        // A long stall ends in true silence.
        assert!(result.concealment.fade_outs >= 1);
    }
}

// MARK: - The reusable lossy-LAN scenario (Rust-only)

/// Rust-only: `LossScenario::lan_lossy` (4 % loss + jitter + Wi-Fi bursts,
/// PCM16 with one copy per frame) meets `PlayoutThresholds::lan_lossy` in
/// balanced mode. The receiver pipeline test replays the same schedule.
#[test]
fn lan_lossy_scenario_meets_its_thresholds() {
    let scenario = LossScenario::lan_lossy();
    let (result, metrics) = scenario.run(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
    println!(
        "lan_lossy[balanced]: {metrics:?}, target={} ms",
        result.final_stats.target_frames * AudioFormat::FRAME_DURATION_MS
    );
    assert!(metrics.unrecoverable > 0, "4 % loss drops some frames with both copies");
    metrics.check(&PlayoutThresholds::lan_lossy()).unwrap();
}
