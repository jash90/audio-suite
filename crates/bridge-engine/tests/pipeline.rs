//! The playout renderer and the sink supervisor on a virtual clock: a fake
//! device pulls the renderer in callbacks at its own (possibly drifting)
//! rate, exactly like the cpal callback does, and the network delivers
//! `LossScenario::lan_lossy()`.

mod support;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use audio_io::{AudioSink, RenderSource, StreamCounters};
use bridge_core::sim::{
    pcm16_payload, sine_max_step, sine_slot, LossScenario, PipelineResult, PlayoutMetrics, PlayoutThresholds,
};
use bridge_core::{
    AudioCodec, AudioDatagram, AudioPacket, JitterBuffer, JitterBufferConfig, JitterLatencyMode, PlayoutReaderShared,
    StallReason,
};
use bridge_engine::{
    jitter_source, PlayoutRenderer, PlayoutShared, RestartReason, SinkSupervisor, SourceFactory, SupervisorConfig,
};
use support::FakeDevice;

/// A boxed renderer over `buffer` and the readouts it reports into.
fn renderer_for(buffer: &Arc<JitterBuffer>) -> (Box<dyn RenderSource>, Arc<PlayoutShared>, Arc<PlayoutReaderShared>) {
    let shared = Arc::new(PlayoutShared::default());
    let reader = Arc::new(PlayoutReaderShared::default());
    let renderer = PlayoutRenderer::new(
        jitter_source(Arc::clone(buffer), Arc::clone(&shared)),
        None,
        Arc::clone(&shared),
        Arc::clone(&reader),
    );
    (Box::new(renderer), shared, reader)
}

/// A device stall: no callbacks from `at` for `seconds` (the OS did not run
/// the device thread; a real device plays a gap meanwhile).
#[derive(Clone, Copy)]
struct Stall {
    at: f64,
    seconds: f64,
}

struct SimOutcome {
    metrics: PlayoutMetrics,
    device_underrun_frames: u64,
    max_carry_frames: usize,
    /// Mean jitter-buffer depth (ms) over the last 10 s of the run.
    mean_depth_end_ms: f64,
}

/// Replays `lan_lossy` through jitter buffer → renderer → a device that
/// pulls `callback_frames` per callback at `rate × (1 + ppm)` (sender time),
/// optionally with stalls.
fn simulate(rate: u32, ppm: f64, callback_frames: usize, stalls: &[Stall], seconds: Option<f64>) -> SimOutcome {
    let mut scenario = LossScenario::lan_lossy();
    if let Some(seconds) = seconds {
        scenario.seconds = seconds;
    }
    let schedule = scenario.schedule();
    let mut arrivals = schedule.arrivals.clone();
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));

    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let counters = Arc::new(StreamCounters::default());
    let (renderer, shared, reader) = renderer_for(&buffer);
    let device = FakeDevice::new("sim", rate);
    let mut sink = device.sink();
    sink.start(renderer, Arc::clone(&counters)).unwrap();
    assert_eq!(shared.device_rate(), rate, "prepare matched the device rate");

    let callback_period = callback_frames as f64 / (f64::from(rate) * (1.0 + ppm * 1e-6));
    let (mut next_arrival, mut next_callback) = (0usize, callback_period);
    let mut warm_up: Option<(bridge_core::JitterBufferStats, bridge_core::ConcealmentStats)> = None;
    let mut max_carry = 0usize;
    let end_window = scenario.seconds - 10.0;
    let mut end = (0.0, 0usize);
    loop {
        let arrival_at = arrivals.get(next_arrival).map_or(f64::INFINITY, |a| a.1);
        let now = arrival_at.min(next_callback);
        if now >= scenario.seconds {
            break;
        }
        if arrival_at == now {
            if let Ok(datagram) = AudioDatagram::decode(&arrivals[next_arrival].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, now);
                }
            }
            next_arrival += 1;
            continue;
        }
        next_callback += callback_period;
        if stalls.iter().any(|s| now >= s.at && now < s.at + s.seconds) {
            continue;
        }
        if warm_up.is_none() && now >= scenario.warm_up_seconds {
            warm_up = Some((buffer.stats(), reader.stats()));
            device.state().capture = true;
        }
        if now >= end_window {
            end.0 += buffer.stats().depth_frames as f64 * 5.0;
            end.1 += 1;
        }
        assert!(device.render(callback_frames));
        max_carry = max_carry.max(shared.carry_frames());
    }
    let (at_warm_up, concealment_at_warm_up) = warm_up.expect("ran past the warm-up");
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
    SimOutcome {
        metrics,
        device_underrun_frames: counters.underrun_frames.load(Ordering::Relaxed),
        max_carry_frames: max_carry,
        mean_depth_end_ms: end.0 / end.1.max(1) as f64,
    }
}

/// `ppm`: how much faster than the sender the device clock runs. The
/// callback drains the reader at the device rate, so a fast device plays
/// `ppm × T` more audio than the sender sends in the measured `T` = 50 s
/// (10 ms at 200 ppm). The jitter buffer has no drift correction other than
/// its target estimator, so that deficit can surface as underrun waits: the
/// concealment allowance grows by those slots (rounded up). A slow device
/// only deepens the buffer, which the latency trim removes; no allowance.
fn check(name: &str, outcome: SimOutcome, rate: u32, ppm: f64) {
    println!(
        "{name}: {:?}, step ratio {:.3}, carry max {} frames, device underruns {}, depth {:.1} ms",
        outcome.metrics,
        outcome.metrics.step_ratio(),
        outcome.max_carry_frames,
        outcome.device_underrun_frames,
        outcome.mean_depth_end_ms,
    );
    assert_eq!(outcome.device_underrun_frames, 0, "device underruns");
    // The only buffering besides the jitter buffer and the device: the
    // resampler surplus, under one frame unless upsampling.
    let carry_limit = if rate > 48_000 { (f64::from(rate) / 48_000.0).ceil() as usize } else { 0 };
    assert!(outcome.max_carry_frames <= carry_limit, "carry {} frames", outcome.max_carry_frames);
    let mut limits = PlayoutThresholds::lan_lossy();
    let measured = LossScenario::lan_lossy().seconds - LossScenario::lan_lossy().warm_up_seconds;
    limits.max_concealed_beyond_lost += (ppm.max(0.0) * 1e-6 * measured / 0.005).ceil() as usize;
    outcome.metrics.check(&limits).unwrap();
}

#[test]
fn lan_lossy_through_the_callback_at_48_khz() {
    check("48k/512", simulate(48_000, 0.0, 512, &[], None), 48_000, 0.0);
}

#[test]
fn lan_lossy_through_the_callback_with_a_5_ms_device_buffer() {
    check("48k/240", simulate(48_000, 0.0, 240, &[], None), 48_000, 0.0);
}

#[test]
fn lan_lossy_through_the_callback_at_44_1_khz() {
    check("44.1k/441", simulate(44_100, 0.0, 441, &[], None), 44_100, 0.0);
}

#[test]
fn lan_lossy_through_the_callback_at_96_khz() {
    check("96k/480", simulate(96_000, 0.0, 480, &[], None), 96_000, 0.0);
}

#[test]
fn lan_lossy_with_a_device_clock_200_ppm_fast() {
    check("48k +200ppm", simulate(48_000, 200.0, 480, &[], None), 48_000, 200.0);
}

#[test]
fn lan_lossy_with_a_device_clock_200_ppm_slow() {
    check("44.1k -200ppm", simulate(44_100, -200.0, 512, &[], None), 44_100, -200.0);
}

#[test]
fn lan_lossy_baseline_with_480_frame_callbacks() {
    // The same device as the +200 ppm case, without the drift.
    check("48k/480", simulate(48_000, 0.0, 480, &[], None), 48_000, 0.0);
}

/// The old pump raised its ring target after every late wake and never
/// lowered it. A device stall of 90 ms (the worst late wake seen live)
/// leaves 90 ms more audio in the jitter buffer; the buffer's latency trim
/// takes it back out down to its slack above the target (20 ms, as on iOS),
/// so the excess stays bounded: five stalls leave no more than one. The
/// target itself moves with the network bursts, the same in every run.
#[test]
fn device_stalls_do_not_raise_the_latency_for_good() {
    let stall = |at: f64| Stall { at, seconds: 0.090 };
    let steady = simulate(48_000, 0.0, 240, &[], Some(60.0));
    let once = simulate(48_000, 0.0, 240, &[stall(30.0)], Some(60.0));
    let five = simulate(48_000, 0.0, 240, &[30.0, 33.0, 36.0, 39.0, 42.0].map(stall), Some(60.0));
    println!(
        "depth over the last 10 s: {:.1} ms steady, {:.1} ms after one stall, {:.1} ms after five",
        steady.mean_depth_end_ms, once.mean_depth_end_ms, five.mean_depth_end_ms
    );
    let slack_ms = 20.0;
    for outcome in [&once, &five] {
        assert_eq!(outcome.device_underrun_frames, 0);
        assert!(
            outcome.mean_depth_end_ms <= steady.mean_depth_end_ms + slack_ms,
            "depth {:.1} ms after stalls, {:.1} ms without",
            outcome.mean_depth_end_ms,
            steady.mean_depth_end_ms
        );
    }
    assert!(five.mean_depth_end_ms <= once.mean_depth_end_ms + 5.0, "stalls accumulate");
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

/// A live receiver on a virtual clock: a packet every 5 ms, a 480-frame
/// device callback every 10 ms (unless `device_alive` says the device is
/// silent at that time), the supervisor every 250 ms.
struct Rig {
    buffer: Arc<JitterBuffer>,
    counters: Arc<StreamCounters>,
    shared: Arc<PlayoutShared>,
    device: FakeDevice,
    supervisor: SinkSupervisor<support::FakeSink>,
    restarts: Vec<(f64, RestartReason)>,
    tick: usize,
}

impl Rig {
    fn new(config: SupervisorConfig) -> Self {
        let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low)));
        let counters = Arc::new(StreamCounters::default());
        let (renderer, shared, reader) = renderer_for(&buffer);
        let rebuild: SourceFactory = {
            let (buffer, shared) = (Arc::clone(&buffer), Arc::clone(&shared));
            Box::new(move || {
                Box::new(PlayoutRenderer::new(
                    jitter_source(Arc::clone(&buffer), Arc::clone(&shared)),
                    None,
                    Arc::clone(&shared),
                    Arc::clone(&reader),
                ))
            })
        };
        let device = FakeDevice::new("Speakers", 48_000);
        let mut rig = Self {
            supervisor: SinkSupervisor::new(device.sink(), Arc::clone(&counters), config, rebuild),
            buffer,
            counters,
            shared,
            device,
            restarts: Vec::new(),
            tick: 0,
        };
        rig.supervisor.start(0.0, renderer).unwrap();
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
            if self.tick % 2 == 1 && device_alive(now) {
                let frames = (480 * self.device.state().rate / 48_000) as usize;
                self.device.render(frames);
            }
            if self.tick.is_multiple_of(50) {
                let stats = self.buffer.stats();
                if let Some(reason) = self.supervisor.evaluate(now, stats.received, stats.played, Some(default(now))) {
                    self.restarts.push((now, reason));
                    let _ = self.supervisor.restart(now, reason);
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
    assert_eq!(rig.shared.device_rate(), 44_100, "the restart prepared the renderer for the new rate");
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
    // The source parked by the failed start was the one restarted with.
    assert_eq!(rig.device.state().starts, 2);
    assert_eq!(rig.supervisor.rebuilt_sources(), 0);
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
fn a_lost_source_is_rebuilt_and_playback_resumes() {
    let mut rig = Rig::new(SupervisorConfig::default());
    rig.run(1.0, |_| true, |_| "Speakers");
    rig.device.state().lose_on_stop = 1;
    rig.counters.errors.fetch_add(1, Ordering::Relaxed);
    rig.run(2.0, |_| true, |_| "Speakers");
    assert_eq!(rig.restarts.len(), 1, "{:?}", rig.restarts);
    assert_eq!(rig.supervisor.rebuilt_sources(), 1);
    let played = rig.buffer.stats().played;
    rig.run(3.0, |_| true, |_| "Speakers");
    assert!(rig.buffer.stats().played > played + 150);
}

#[test]
fn a_default_switch_to_the_bridge_virtual_device_is_not_followed() {
    let config = SupervisorConfig { follow_default_device: true, ..SupervisorConfig::default() };
    let mut rig = Rig::new(config);
    rig.run(1.0, |_| true, |_| "Speakers");
    // The Mac starts streaming: it makes its virtual device the default.
    rig.run(3.0, |_| true, |_| "iPhone (Mac Audio Bridge)");
    assert!(rig.restarts.is_empty(), "{:?}", rig.restarts);
    // Streaming ends and the Mac restores the previous output: still no
    // restart. A real change afterwards is followed.
    rig.run(4.0, |_| true, |_| "Speakers");
    assert!(rig.restarts.is_empty(), "{:?}", rig.restarts);
    rig.device.state().name = "Headphones".into();
    rig.run(5.0, |_| true, |_| "Headphones");
    assert_eq!(rig.restarts.iter().map(|r| r.1).collect::<Vec<_>>(), vec![RestartReason::DefaultDeviceChanged]);
}
