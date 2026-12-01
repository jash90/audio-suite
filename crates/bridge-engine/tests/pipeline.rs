//! The playout pump and the sink supervisor on a virtual clock: a fake device
//! consumes the ring in callbacks at its own (possibly drifting) rate, the
//! pump wakes every ~2 ms with scheduling jitter, and the network delivers
//! `LossScenario::lan_lossy()`.

mod support;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use audio_io::{AudioSink, SpscConsumer, StreamCounters};
use bridge_core::sim::{
    pcm16_payload, sine_max_step, sine_slot, LossScenario, PipelineResult, PlayoutMetrics, PlayoutThresholds,
    SplitMix64,
};
use bridge_core::{
    spsc_ring, AudioCodec, AudioDatagram, AudioPacket, JitterBuffer, JitterBufferConfig, JitterLatencyMode,
    PlayoutSlot, StallReason,
};
use bridge_engine::{PlayoutPump, PumpConfig, RestartReason, SinkSupervisor, SupervisorConfig};
use support::FakeDevice;

type Source = Box<dyn FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot>;

fn pump_for(
    buffer: &Arc<JitterBuffer>,
    counters: &Arc<StreamCounters>,
    rate: u32,
) -> (PlayoutPump<Source>, SpscConsumer) {
    let (producer, consumer) = spsc_ring(PumpConfig::default().ring_capacity_samples);
    let buffer = Arc::clone(buffer);
    let source: Source = Box::new(move |p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s));
    let pump = PlayoutPump::new(source, None, producer, Arc::clone(counters), rate, PumpConfig::default());
    (pump, consumer)
}

struct SimOutcome {
    metrics: PlayoutMetrics,
    ring_underrun_frames: u64,
    mean_ring_ms: f64,
    max_ring_ms: f64,
    min_ring_frames: usize,
    callback_frames: usize,
    target_frames: usize,
    max_ring_frames: usize,
}

/// Replays `lan_lossy` through jitter buffer → pump → ring → a device that
/// renders `callback_frames` per callback at `rate × (1 + ppm)` (sender
/// time). The pump wakes every 2 ms plus 0–1 ms of scheduling jitter.
fn simulate(rate: u32, ppm: f64, callback_frames: usize) -> SimOutcome {
    let scenario = LossScenario::lan_lossy();
    let schedule = scenario.schedule();
    let mut arrivals = schedule.arrivals.clone();
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));

    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let counters = Arc::new(StreamCounters::default());
    let (mut pump, consumer) = pump_for(&buffer, &counters, rate);
    pump.set_wake_slack_frames((0.003 * f64::from(rate)).ceil() as usize);
    let reader = pump.reader_shared();
    let device = FakeDevice::new("sim", rate);
    let mut sink = device.sink();
    pump.prime();
    sink.start(consumer, Arc::clone(&counters)).unwrap();

    let callback_period = callback_frames as f64 / (f64::from(rate) * (1.0 + ppm * 1e-6));
    let mut random = SplitMix64::new(0x5EED);
    let (mut next_arrival, mut next_wake, mut next_callback) = (0usize, 0.002, callback_period);
    let mut warm_up: Option<(usize, bridge_core::JitterBufferStats, bridge_core::ConcealmentStats)> = None;
    // Time-weighted ring fill after the warm-up (the latency the ring adds),
    // and the fill each callback finds.
    let (mut fill_integral, mut measured_time, mut last_event) = (0.0, 0.0, 0.0);
    let (mut max_fill, mut min_fill) = (0usize, usize::MAX);
    loop {
        let arrival_at = arrivals.get(next_arrival).map_or(f64::INFINITY, |a| a.1);
        let now = arrival_at.min(next_wake).min(next_callback);
        if now >= scenario.seconds {
            break;
        }
        if warm_up.is_some() {
            fill_integral += pump.ring_fill_frames() as f64 * (now - last_event);
            measured_time += now - last_event;
        }
        last_event = now;
        if arrival_at == now {
            if let Ok(datagram) = AudioDatagram::decode(&arrivals[next_arrival].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, now);
                }
            }
            next_arrival += 1;
        } else if next_wake == now {
            while pump.step() {}
            next_wake += 0.002 + random.uniform(0.0, 0.001);
        } else {
            if warm_up.is_none() && now >= scenario.warm_up_seconds {
                let samples = device.state().output.len();
                warm_up = Some((samples, buffer.stats(), reader.stats()));
                device.state().capture = true;
            }
            let fill = pump.ring_fill_frames();
            if warm_up.is_some() {
                max_fill = max_fill.max(fill);
                min_fill = min_fill.min(fill);
            }
            assert!(device.render(callback_frames));
            next_callback += callback_period;
        }
    }
    let (_, at_warm_up, concealment_at_warm_up) = warm_up.expect("ran past the warm-up");
    let output = std::mem::take(&mut device.state().output);
    let result = PipelineResult {
        output,
        final_stats: buffer.stats(),
        at_warm_up,
        concealment: reader.stats(),
        concealment_at_warm_up,
        warm_up_sample: 0,
        max_target_after_warm_up: 0,
    };
    let mut metrics = PlayoutMetrics::measure(
        result.measured_output(),
        &result.stats_after_warm_up(),
        &result.concealment_after_warm_up(),
        schedule.unrecoverable,
        scenario.frequency,
    );
    // Downstream of the resampler the sine has fewer samples per cycle, so
    // its own largest step grows by 48 kHz / rate: compare against the sine
    // at the device rate (2 sin(π f / rate) × 0.5).
    metrics.sine_max_step = sine_max_step(scenario.frequency * 48_000.0 / f64::from(rate), 0.5);
    let to_ms = |frames: f64| frames * 1000.0 / f64::from(rate);
    SimOutcome {
        metrics,
        ring_underrun_frames: counters.underrun_frames.load(Ordering::Relaxed),
        mean_ring_ms: to_ms(fill_integral / measured_time),
        max_ring_ms: to_ms(max_fill as f64),
        min_ring_frames: min_fill,
        callback_frames: pump.callback_frames(),
        target_frames: pump.target_frames(),
        max_ring_frames: max_fill,
    }
}

/// `ppm`: how much faster than the sender the device clock runs. The pump
/// drains the reader at the device rate, so a fast device plays `ppm × T`
/// more audio than the sender sends in the measured `T` = 50 s (10 ms at
/// 200 ppm). The jitter buffer has no drift correction other than its target
/// estimator, so that deficit can surface as underrun waits: the concealment
/// allowance grows by those slots (rounded up). A slow device only deepens
/// the buffer, which the latency trim removes; no allowance. Measured:
/// 48 kHz / 480-frame callbacks conceal 24 slots at 0 ppm (7 beyond the 17
/// lost, as the in-process bridge-core pipeline) and 26 at +200 ppm: the
/// two extra slots are the 10 ms of drift.
fn check(name: &str, outcome: SimOutcome, callback_frames: usize, ppm: f64) {
    println!(
        "{name}: {:?}, step ratio {:.3}, ring mean {:.1} ms max {:.1} ms min {} frames, device underruns {}",
        outcome.metrics,
        outcome.metrics.step_ratio(),
        outcome.mean_ring_ms,
        outcome.max_ring_ms,
        outcome.min_ring_frames,
        outcome.ring_underrun_frames
    );
    assert_eq!(outcome.ring_underrun_frames, 0, "ring underruns");
    assert!(outcome.min_ring_frames >= callback_frames, "a callback found less than it needs");
    assert_eq!(outcome.callback_frames, callback_frames, "callback size learned from the counters");
    let mut limits = PlayoutThresholds::lan_lossy();
    let measured = LossScenario::lan_lossy().seconds - LossScenario::lan_lossy().warm_up_seconds;
    limits.max_concealed_beyond_lost += (ppm.max(0.0) * 1e-6 * measured / 0.005).ceil() as usize;
    outcome.metrics.check(&limits).unwrap();
}

#[test]
fn lan_lossy_through_the_pump_at_48_khz() {
    check("48k", simulate(48_000, 0.0, 512), 512, 0.0);
}

#[test]
fn lan_lossy_through_the_pump_at_44_1_khz() {
    check("44.1k", simulate(44_100, 0.0, 441), 441, 0.0);
}

#[test]
fn lan_lossy_with_a_device_clock_200_ppm_fast() {
    check("48k +200ppm", simulate(48_000, 200.0, 480), 480, 200.0);
}

#[test]
fn lan_lossy_with_a_device_clock_200_ppm_slow() {
    check("44.1k -200ppm", simulate(44_100, -200.0, 512), 512, -200.0);
}

#[test]
fn ring_stays_near_its_target() {
    let outcome = simulate(48_000, 0.0, 512);
    // Target: 512 + 2 × 240 = 992 frames (20.7 ms). The pump writes whole
    // 5 ms units, so it stops between the target and one unit above it; a
    // callback then takes 512 frames at once and the next wake refills.
    assert_eq!(outcome.target_frames, 992);
    assert!(outcome.max_ring_frames < 992 + 240, "max {} frames", outcome.max_ring_frames);
    assert!(outcome.mean_ring_ms < (992.0 + 240.0) / 48.0, "mean {:.1} ms", outcome.mean_ring_ms);
}

// MARK: - Supervisor

const SLOT: f64 = 0.005;

fn packet(sequence: u32) -> AudioPacket {
    AudioPacket::new(
        AudioCodec::Pcm16,
        sequence,
        u64::from(sequence) * 240,
        pcm16_payload(&sine_slot(sequence as usize, 1000.0, 0.5)),
    )
}

/// A live receiver on a virtual clock: a packet every 5 ms, the pump every
/// 5 ms, a 480-frame device callback every 10 ms (unless `device_alive`
/// says the device is silent at that time), the supervisor every 250 ms.
struct Rig {
    buffer: Arc<JitterBuffer>,
    counters: Arc<StreamCounters>,
    pump: PlayoutPump<Source>,
    device: FakeDevice,
    supervisor: SinkSupervisor<support::FakeSink>,
    restarts: Vec<(f64, RestartReason)>,
    tick: usize,
}

impl Rig {
    fn new(config: SupervisorConfig) -> Self {
        let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low)));
        let counters = Arc::new(StreamCounters::default());
        let (pump, consumer) = pump_for(&buffer, &counters, 48_000);
        let device = FakeDevice::new("Speakers", 48_000);
        let mut rig = Self {
            supervisor: SinkSupervisor::new(device.sink(), Arc::clone(&counters), config),
            buffer,
            counters,
            pump,
            device,
            restarts: Vec::new(),
            tick: 0,
        };
        rig.supervisor.start(0.0, consumer, &mut rig.pump).unwrap();
        rig
    }

    fn now(&self) -> f64 {
        self.tick as f64 * SLOT
    }

    /// Runs until `until` seconds; `default` names the default output.
    fn run(&mut self, until: f64, device_alive: impl Fn(f64) -> bool, default: impl Fn(f64) -> &'static str) {
        while self.now() < until {
            let now = self.now();
            self.buffer.insert(&packet(self.tick as u32), now);
            while self.pump.step() {}
            if self.tick % 2 == 1 && device_alive(now) {
                let frames = (480 * self.device.state().rate / 48_000) as usize;
                self.device.render(frames);
            }
            if self.tick % 50 == 0 {
                let stats = self.buffer.stats();
                if let Some(reason) = self.supervisor.evaluate(now, stats.received, stats.played, Some(default(now))) {
                    self.restarts.push((now, reason));
                    let _ = self.supervisor.restart(now, reason, &mut self.pump);
                }
            }
            self.tick += 1;
        }
    }
}

#[test]
fn watchdog_restarts_a_stalled_device() {
    let mut rig = Rig::new(SupervisorConfig::default());
    let starts_before = rig.device.state().starts;
    // The device stops calling back at 2 s; the restart (a new stream)
    // brings it back.
    let stalled_from = 2.0;
    let restarted = std::cell::Cell::new(false);
    let device = rig.device.clone();
    rig.run(
        8.0,
        |now| {
            if device.state().starts > starts_before {
                restarted.set(true);
            }
            now < stalled_from || restarted.get()
        },
        |_| "Speakers",
    );
    assert_eq!(rig.restarts.len(), 1, "{:?}", rig.restarts);
    let (at, reason) = rig.restarts[0];
    assert_eq!(reason, RestartReason::Watchdog(StallReason::RenderStopped));
    assert!((stalled_from + 1.0..stalled_from + 2.0).contains(&at), "restart at {at}");
    assert_eq!(rig.device.state().starts, 2);
    assert_eq!(rig.device.state().stops, 1);
    assert_eq!(rig.supervisor.restarts(), 1);
    let played_before = rig.buffer.stats().played;
    rig.run(9.0, |_| true, |_| "Speakers");
    assert!(rig.buffer.stats().played > played_before + 150, "playback resumed after the restart");
}

#[test]
fn device_error_restarts_the_sink_once() {
    let mut rig = Rig::new(SupervisorConfig::default());
    rig.run(1.0, |_| true, |_| "Speakers");
    rig.counters.errors.fetch_add(1, Ordering::Relaxed);
    rig.run(4.0, |_| true, |_| "Speakers");
    assert_eq!(rig.restarts.len(), 1, "{:?}", rig.restarts);
    assert_eq!(rig.restarts[0].1, RestartReason::DeviceError);
    assert!(rig.restarts[0].0 <= 1.25);
    assert_eq!(rig.device.state().starts, 2);
    assert!(rig.supervisor.running().is_some());
}

#[test]
fn repeated_device_errors_back_off() {
    let mut rig = Rig::new(SupervisorConfig::default());
    rig.run(0.5, |_| true, |_| "Speakers");
    // A device that errors right after every start, with no playback
    // progress in between: restarts at 1, 2, 4, 8 s spacing (capped).
    let counters = Arc::clone(&rig.counters);
    for _ in 0..40 {
        counters.errors.fetch_add(1, Ordering::Relaxed);
        let until = rig.now() + 0.25;
        rig.run(until, |_| false, |_| "Speakers");
    }
    let times: Vec<f64> = rig.restarts.iter().map(|r| r.0).collect();
    assert!(times.len() <= 5, "too many restarts: {times:?}");
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= 0.99, "restarts too close: {times:?}");
    }
}

#[test]
fn default_output_change_restarts_at_the_new_rate() {
    let config = SupervisorConfig { follow_default_device: true, ..SupervisorConfig::default() };
    let mut rig = Rig::new(config);
    rig.run(1.0, |_| true, |_| "Speakers");
    assert!(rig.restarts.is_empty());
    {
        let mut state = rig.device.state();
        state.name = "Headphones".into();
        state.rate = 44_100;
    }
    rig.run(2.0, |_| true, |now| if now < 1.5 { "Speakers" } else { "Headphones" });
    assert_eq!(rig.restarts.len(), 1, "{:?}", rig.restarts);
    assert_eq!(rig.restarts[0].1, RestartReason::DefaultDeviceChanged);
    assert_eq!(rig.pump.device_rate(), 44_100);
    assert_eq!(rig.supervisor.running().unwrap().name, "Headphones");
    let played = rig.buffer.stats().played;
    rig.run(3.0, |_| true, |_| "Headphones");
    assert!(rig.buffer.stats().played > played + 150);
    assert_eq!(rig.restarts.len(), 1);
}

#[test]
fn failed_start_is_retried_with_the_parked_ring() {
    let mut rig = Rig::new(SupervisorConfig::default());
    rig.run(0.5, |_| true, |_| "Speakers");
    rig.device.state().fail_starts = 1;
    rig.counters.errors.fetch_add(1, Ordering::Relaxed);
    rig.run(3.0, |_| true, |_| "Speakers");
    let reasons: Vec<RestartReason> = rig.restarts.iter().map(|r| r.1).collect();
    assert_eq!(reasons, vec![RestartReason::DeviceError, RestartReason::StartFailed]);
    assert!(rig.restarts[1].0 - rig.restarts[0].0 >= 0.99);
    assert!(rig.supervisor.running().is_some());
    // The ring parked by the failed start was the one restarted with.
    assert_eq!(rig.device.state().starts, 2);
    let played = rig.buffer.stats().played;
    rig.run(4.0, |_| true, |_| "Speakers");
    assert!(rig.buffer.stats().played > played + 150);
}

#[test]
fn failed_restarts_back_off_one_step_per_attempt() {
    let mut rig = Rig::new(SupervisorConfig::default());
    rig.run(0.5, |_| true, |_| "Speakers");
    rig.device.state().fail_starts = 3;
    rig.counters.errors.fetch_add(1, Ordering::Relaxed);
    rig.run(12.0, |_| true, |_| "Speakers");
    let times: Vec<f64> = rig.restarts.iter().map(|r| r.0).collect();
    let gaps: Vec<f64> = times.windows(2).map(|w| (w[1] - w[0]).round()).collect();
    // Error at 0.5 s, then failed starts retried 1, 2 and 4 s apart.
    assert_eq!(gaps, vec![1.0, 2.0, 4.0], "restarts at {times:?}");
    assert!(rig.supervisor.running().is_some());
}

#[test]
fn lan_lossy_baseline_with_480_frame_callbacks() {
    // The same device as the +200 ppm case, without the drift.
    check("48k/480", simulate(48_000, 0.0, 480), 480, 0.0);
}
