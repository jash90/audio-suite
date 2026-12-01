//! Port of Swift `JitterBufferSimulationTests.swift`: the jitter buffer alone
//! over long seeded network simulations (uniform jitter and loss, a jitter
//! step, a transient, Wi-Fi power-save bursts).

use bridge_core::sim::SplitMix64;
use bridge_core::{
    sequence_is_after, AudioCodec, AudioFormat, AudioPacket, AudioPacketFlags, JitterBuffer, JitterBufferConfig,
    JitterBufferOutput, JitterBufferStats, JitterLatencyMode,
};

/// One packet landing on the receiver.
#[derive(Clone, Copy)]
struct Arrival {
    sequence: u32,
    time: f64,
}

fn sort_arrivals(arrivals: &mut [Arrival]) {
    arrivals.sort_by(|a, b| a.time.total_cmp(&b.time).then(a.sequence.cmp(&b.sequence)));
}

struct SimulationReport {
    final_stats: JitterBufferStats,
    at_warm_up: JitterBufferStats,
    /// Stats one second after the jitter step (`at_warm_up` without a step).
    at_grace: JitterBufferStats,
    frames_sent: usize,
    warm_up_frame: usize,
    grace_frame: usize,
    max_target_after_warm_up: usize,
    drop_percent_after_warm_up: f64,
}

struct Simulation {
    seed: u64,
    max_delay: f64,
    drop_rate: f64,
    duration: f64,
    warm_up: f64,
    step_at: Option<f64>,
    max_delay_after_step: Option<f64>,
    grace: f64,
    config: JitterBufferConfig,
}

impl Simulation {
    fn new(seed: u64, max_delay: f64, drop_rate: f64) -> Self {
        Self {
            seed,
            max_delay,
            drop_rate,
            duration: 60.0,
            warm_up: 2.0,
            step_at: None,
            max_delay_after_step: None,
            grace: 1.0,
            config: JitterBufferConfig::default(),
        }
    }

    /// The sender emits one frame every 5 ms; every packet gets a uniform
    /// random delay in `0..<max_delay` and is dropped with `drop_rate`; from
    /// `step_at` on the delay bound becomes `max_delay_after_step`.
    fn run(&self) -> SimulationReport {
        let frame_duration = AudioFormat::FRAME_DURATION;
        let total_frames = (self.duration / frame_duration).round() as usize;
        let warm_up_frame = (self.warm_up / frame_duration).round() as usize;
        let grace_frame =
            self.step_at.map(|s| ((s + self.grace) / frame_duration).round() as usize).unwrap_or(warm_up_frame);
        let mut rng = SplitMix64::new(self.seed);
        let mut arrivals = Vec::with_capacity(total_frames);
        let mut dropped_after_warm_up = 0;
        for index in 0..total_frames {
            let send_time = index as f64 * frame_duration;
            let bound = if send_time >= self.step_at.unwrap_or(f64::INFINITY) {
                self.max_delay_after_step.unwrap_or(self.max_delay)
            } else {
                self.max_delay
            };
            let delay = rng.uniform(0.0, bound);
            if rng.uniform(0.0, 1.0) < self.drop_rate {
                if index >= warm_up_frame {
                    dropped_after_warm_up += 1;
                }
                continue;
            }
            arrivals.push(Arrival { sequence: index as u32, time: send_time + delay });
        }
        sort_arrivals(&mut arrivals);
        run_stream(
            &arrivals,
            total_frames,
            warm_up_frame,
            self.step_at.map(|_| grace_frame),
            self.config.clone(),
            dropped_after_warm_up,
        )
    }
}

/// Wi-Fi power-save: 2-8 ms base delay; every 100 ms the AP holds the last
/// 100 ms of packets and releases them after a per-burst hold of 60-120 ms.
/// 1 % of packets is dropped.
fn simulate_wifi_burst(seed: u64, mode: JitterLatencyMode) -> SimulationReport {
    let (duration, warm_up) = (60.0, 3.0);
    let frame_duration = AudioFormat::FRAME_DURATION;
    let total_frames = (duration / frame_duration).round() as usize;
    let warm_up_frame = (warm_up / frame_duration).round() as usize;
    let burst_frames = AudioFormat::frames(100.0);
    let mut rng = SplitMix64::new(seed);
    let mut arrivals = Vec::with_capacity(total_frames);
    let mut dropped_after_warm_up = 0;
    let mut hold = 0.0;
    for index in 0..total_frames {
        if index % burst_frames == 0 {
            hold = 0.060 + rng.uniform(0.0, 0.060);
        }
        let send_time = index as f64 * frame_duration;
        let base = 0.002 + rng.uniform(0.0, 0.006);
        if rng.uniform(0.0, 1.0) < 0.01 {
            if index >= warm_up_frame {
                dropped_after_warm_up += 1;
            }
            continue;
        }
        let release = (index - index % burst_frames) as f64 * frame_duration + hold;
        arrivals.push(Arrival { sequence: index as u32, time: (send_time + base).max(release) });
    }
    sort_arrivals(&mut arrivals);
    run_stream(
        &arrivals,
        total_frames,
        warm_up_frame,
        None,
        JitterBufferConfig::latency(mode),
        dropped_after_warm_up,
    )
}

/// Inserts every packet whose arrival time has come, pops one slot per 5 ms
/// tick, and samples the statistics.
fn run_stream(
    arrivals: &[Arrival],
    total_frames: usize,
    warm_up_frame: usize,
    grace_frame: Option<usize>,
    config: JitterBufferConfig,
    dropped_after_warm_up: usize,
) -> SimulationReport {
    let payload = vec![0x5Au8; AudioFormat::PCM16_FRAME_BYTES];
    let buffer = JitterBuffer::new(config);
    let mut next = 0;
    let mut at_warm_up = JitterBufferStats::default();
    let mut at_grace = JitterBufferStats::default();
    let mut max_target = 0;
    let mut last_played: Option<u32> = None;
    let mut played_in_order = true;
    for tick in 0..total_frames {
        let now = tick as f64 * AudioFormat::FRAME_DURATION;
        while next < arrivals.len() && arrivals[next].time <= now {
            let arrival = arrivals[next];
            next += 1;
            buffer.insert(
                &AudioPacket {
                    codec: AudioCodec::Pcm16,
                    flags: AudioPacketFlags::NONE,
                    sequence: arrival.sequence,
                    sample_time: arrival.sequence as u64 * AudioFormat::SAMPLES_PER_FRAME as u64,
                    payload: payload.clone(),
                    is_redundant: false,
                    frame_slots: 1,
                    copy_payload: None,
                    is_low_rate_copy: false,
                },
                arrival.time,
            );
        }
        if let JitterBufferOutput::Packet(packet) = buffer.pop() {
            if let Some(last) = last_played {
                if !sequence_is_after(packet.sequence, last) {
                    played_in_order = false;
                }
            }
            last_played = Some(packet.sequence);
        }
        if tick + 1 == warm_up_frame {
            at_warm_up = buffer.stats();
        }
        if let Some(grace) = grace_frame {
            if tick + 1 == grace && grace != warm_up_frame {
                at_grace = buffer.stats();
            }
        }
        if tick >= warm_up_frame {
            max_target = max_target.max(buffer.stats().target_frames);
        }
    }
    // Global invariant regardless of the network: every played frame is
    // strictly newer than the previous one.
    assert!(played_in_order);
    SimulationReport {
        final_stats: buffer.stats(),
        at_grace: if grace_frame.is_none() { at_warm_up.clone() } else { at_grace },
        at_warm_up,
        frames_sent: total_frames,
        warm_up_frame,
        grace_frame: grace_frame.unwrap_or(warm_up_frame),
        max_target_after_warm_up: max_target,
        drop_percent_after_warm_up: dropped_after_warm_up as f64 / (total_frames - warm_up_frame) as f64 * 100.0,
    }
}

/// Swift: "60 s of 0-60 ms jitter and 5% loss meets the acceptance numbers"
#[test]
fn heavy_jitter_meets_acceptance() {
    let r = Simulation::new(0x5EED_C0FF_EE01, 0.060, 0.05).run();
    let frames = (r.frames_sent - r.warm_up_frame) as f64;
    let late_percent = (r.final_stats.late - r.at_warm_up.late) as f64 / frames * 100.0;
    let lost_percent = (r.final_stats.lost - r.at_warm_up.lost) as f64 / frames * 100.0;
    let rebuffers = r.final_stats.rebuffers - r.at_warm_up.rebuffers;
    let buffering_pops = r.final_stats.buffering_pops - r.at_warm_up.buffering_pops;
    println!(
        "simulation[heavy]: late%={late_percent:.3}, underruns={}, maxTarget={}, lost%={lost_percent:.2}, \
         simulatedDrop={:.2}%, rebuffers={rebuffers}, bufferingPops={buffering_pops}, finalTarget={}, trimmed={}",
        r.final_stats.underruns - r.at_warm_up.underruns,
        r.max_target_after_warm_up,
        r.drop_percent_after_warm_up,
        r.final_stats.target_frames,
        r.final_stats.trimmed
    );
    assert!(late_percent <= 0.5);
    assert_eq!(r.final_stats.underruns - r.at_warm_up.underruns, 0);
    assert!(r.max_target_after_warm_up <= JitterBufferConfig::default().max_target_frames);
    assert!((lost_percent - r.drop_percent_after_warm_up).abs() <= 1.0);
    // Once adapted, the steady state neither rebuffers nor stalls.
    assert_eq!(rebuffers, 0);
    assert_eq!(buffering_pops, 0);
}

/// Swift: "0-10 ms jitter settles at the minimum target"
#[test]
fn light_jitter_settles_at_minimum_target() {
    let r = Simulation::new(0x5EED_C0FF_EE02, 0.010, 0.05).run();
    let min_target = JitterBufferConfig::default().min_target_frames;
    assert_eq!(r.final_stats.target_frames, min_target);
    assert_eq!(r.max_target_after_warm_up, min_target);
    assert_eq!(r.final_stats.underruns, 0);
    assert_eq!(r.final_stats.rebuffers, 0);
    assert_eq!(r.final_stats.buffering_pops, 0);
}

/// Swift: "Jitter step from 0-10 ms to 0-60 ms rebuilds the cushion cheaply"
#[test]
fn jitter_step_rebuilds_cushion_cheaply() {
    // 20 s of light jitter, then 40 s of heavy jitter from the step on.
    let r = Simulation {
        step_at: Some(20.0),
        max_delay_after_step: Some(0.060),
        ..Simulation::new(0x5EED_C0FF_EE03, 0.010, 0.05)
    }
    .run();
    let frames_after_grace = (r.frames_sent - r.grace_frame) as f64;
    let late_percent = (r.final_stats.late - r.at_grace.late) as f64 / frames_after_grace * 100.0;
    println!(
        "simulation[step]: rebuffers={}, bufferingPops={}, late%(after grace)={late_percent:.3}, underruns={}, \
         waitFrames={}, underrunFrames={}, finalTarget={}",
        r.final_stats.rebuffers,
        r.final_stats.buffering_pops,
        r.final_stats.underruns,
        r.final_stats.wait_frames,
        r.final_stats.underrun_frames,
        r.final_stats.target_frames
    );
    // No rebuild and no silence gap; at most 80 ms of waiting in total.
    assert_eq!(r.final_stats.rebuffers, 0);
    assert_eq!(r.final_stats.buffering_pops, 0);
    assert!(r.final_stats.underrun_frames + r.final_stats.wait_frames <= AudioFormat::frames(80.0));
    // One second after the step the new cushion is in place.
    assert!(late_percent <= 1.0);
}

/// Swift: "After a 0-200 ms transient calms down, target and real depth both return to the floor"
#[test]
fn transient_decays_target_and_depth() {
    // 10 s of 0-200 ms jitter, then 120 s of 0-10 ms jitter, balanced mode
    // (its 45 s max window must expire before the decay starts).
    let r = Simulation {
        duration: 130.0,
        step_at: Some(10.0),
        max_delay_after_step: Some(0.010),
        config: JitterBufferConfig::latency(JitterLatencyMode::Balanced),
        ..Simulation::new(0x5EED_C0FF_EE05, 0.200, 0.01)
    }
    .run();
    let frames_after_grace = (r.frames_sent - r.grace_frame) as f64;
    let late_percent = (r.final_stats.late - r.at_grace.late) as f64 / frames_after_grace * 100.0;
    println!(
        "simulation[transient]: maxTarget={}, finalTarget={}, finalDepth={}, trimmed={}, late%={late_percent:.3}",
        r.max_target_after_warm_up, r.final_stats.target_frames, r.final_stats.depth_frames, r.final_stats.trimmed
    );
    let floor = JitterBufferConfig::latency(JitterLatencyMode::Balanced).min_target_frames;
    assert!(r.max_target_after_warm_up >= AudioFormat::frames(180.0)); // the transient did raise it
    assert_eq!(r.final_stats.target_frames, floor);
    // The latency itself follows: depth within target + trim slack.
    assert!(r.final_stats.depth_frames <= floor + AudioFormat::frames(20.0));
    assert!(late_percent <= 0.5);
}

/// Swift: "Wi-Fi power-save bursts (100 ms batches, 60-120 ms holds) survive in balanced mode"
#[test]
fn wifi_burst_delivery_survives() {
    let r = simulate_wifi_burst(0x5EED_C0FF_EE04, JitterLatencyMode::Balanced);
    let frames = (r.frames_sent - r.warm_up_frame) as f64;
    let late_percent = (r.final_stats.late - r.at_warm_up.late) as f64 / frames * 100.0;
    let underruns = r.final_stats.underruns - r.at_warm_up.underruns;
    println!(
        "simulation[burst]: late%={late_percent:.3}, underruns={underruns}, maxTarget={}, simulatedDrop={:.2}%",
        r.max_target_after_warm_up, r.drop_percent_after_warm_up
    );
    // After the 3 s warm-up: essentially no packet misses its playout slot,
    // the buffer never drains, and the target stays inside the ceiling.
    assert!(late_percent <= 0.5);
    assert!(underruns <= 2);
    assert!(r.max_target_after_warm_up <= JitterBufferConfig::latency(JitterLatencyMode::Balanced).max_target_frames);
}
