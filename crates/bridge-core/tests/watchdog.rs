//! Port of Swift `PlaybackWatchdogTests.swift`.

use bridge_core::{PlaybackWatchdog, StallReason, WatchdogVerdict};

#[derive(Default)]
struct Counters {
    received: usize,
    played: usize,
    renders: usize,
}

/// Drives the watchdog at 4 Hz with packets arriving at 100/s; `playing`
/// decides whether 25 frames are played per tick, `rendering` whether the
/// render callback runs. Returns the verdicts, one per tick.
fn drive(
    watchdog: &mut PlaybackWatchdog,
    start: f64,
    ticks: usize,
    counters: &mut Counters,
    arriving: bool,
    playing: bool,
    rendering: bool,
) -> Vec<WatchdogVerdict> {
    let mut verdicts = Vec::new();
    for tick in 0..ticks {
        if arriving {
            counters.received += 25;
        }
        if playing {
            counters.played += 25;
        }
        if rendering || playing {
            counters.renders += 50;
        }
        verdicts.push(watchdog.evaluate(
            start + tick as f64 * 0.25,
            counters.received,
            counters.played,
            counters.renders,
        ));
    }
    verdicts
}

use WatchdogVerdict::{Healthy, Restart, Suspect};

/// Swift: "Steady playback is healthy"
#[test]
fn steady_playback_is_healthy() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    let verdicts = drive(&mut watchdog, 0.0, 40, &mut c, true, true, false);
    assert!(verdicts.iter().all(|v| *v == Healthy));
}

/// Swift: "No arrivals and no playback is idle, never a restart"
#[test]
fn idle_is_healthy() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    let verdicts = drive(&mut watchdog, 0.0, 40, &mut c, false, false, false);
    assert!(verdicts.iter().all(|v| *v == Healthy));
}

/// Swift: "Arrivals with nothing played for 1 s trigger a restart; engine-stopped reason"
#[test]
fn stalled_engine_triggers_restart() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    drive(&mut watchdog, 0.0, 4, &mut c, true, true, false);
    // From t = 1.0 the engine stops: arrivals continue, no renders.
    let verdicts = drive(&mut watchdog, 1.0, 5, &mut c, true, false, false);
    // Stall starts at 1.0; 1.25/1.5/1.75 are suspect; 2.0 is 1 s later.
    assert_eq!(verdicts, [Suspect, Suspect, Suspect, Suspect, Restart(StallReason::RenderStopped)]);
}

/// Swift: "Render calls without playable frames report nothingPlayable"
#[test]
fn rendering_but_nothing_playable() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    drive(&mut watchdog, 0.0, 1, &mut c, true, false, false);
    let verdicts = drive(&mut watchdog, 0.25, 5, &mut c, true, false, true);
    assert_eq!(verdicts.last(), Some(&Restart(StallReason::NothingPlayable)));
}

/// Swift: "Prebuffering shorter than the threshold is not a stall"
#[test]
fn short_prebuffer_is_not_a_stall() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    drive(&mut watchdog, 0.0, 1, &mut c, true, false, false);
    // 500 ms of prebuffering, then playback.
    let prebuffer = drive(&mut watchdog, 0.25, 2, &mut c, true, false, false);
    let playing = drive(&mut watchdog, 0.75, 20, &mut c, true, true, false);
    assert!(!prebuffer.iter().any(|v| matches!(v, Restart(_))));
    assert!(playing.iter().all(|v| *v == Healthy));
}

/// Swift: "A gap in arrivals ends the stall clock"
#[test]
fn arrival_gap_resets_stall() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    drive(&mut watchdog, 0.0, 1, &mut c, true, false, false);
    drive(&mut watchdog, 0.25, 3, &mut c, true, false, false);
    // One evaluation with no arrivals: idle again.
    let idle = drive(&mut watchdog, 1.0, 1, &mut c, false, false, false);
    assert_eq!(idle, [Healthy]);
    // Arrivals resume: the 1 s threshold counts from scratch.
    let resumed = drive(&mut watchdog, 1.25, 4, &mut c, true, false, false);
    assert_eq!(resumed, [Suspect, Suspect, Suspect, Suspect]);
}

/// Swift: "Failed restarts back off exponentially and reset once playback resumes"
#[test]
fn restarts_back_off() {
    let mut watchdog = PlaybackWatchdog::default();
    let mut c = Counters::default();
    drive(&mut watchdog, 0.0, 1, &mut c, true, false, false);

    let mut restart_times: Vec<f64> = Vec::new();
    for tick in 1..=80 {
        // 20 s of stall
        let now = tick as f64 * 0.25;
        c.received += 25;
        if let Restart(_) = watchdog.evaluate(now, c.received, c.played, c.renders) {
            restart_times.push(now);
            watchdog.record_restart(now);
        }
    }
    // First restart after 1 s of stall, then spaced by max(stall, backoff):
    // 1 s backoff → next at +1.25 (new stall clock), 2 s, 4 s, 8 s.
    assert_eq!(restart_times.first(), Some(&1.25));
    let gaps: Vec<f64> = restart_times.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.len() >= 3);
    for pair in gaps.windows(2) {
        assert!(pair[1] >= pair[0]);
    }
    assert!(*gaps.last().unwrap() >= 4.0);
    assert_eq!(watchdog.consecutive_restarts(), restart_times.len());

    // Playback resumes: the backoff resets.
    c.played += 25;
    c.received += 25;
    assert_eq!(watchdog.evaluate(20.25, c.received, c.played, c.renders), Healthy);
    assert_eq!(watchdog.consecutive_restarts(), 0);
}

/// Swift: "Counters that go backwards re-baseline instead of tripping"
#[test]
fn counters_reset_rebaseline() {
    let mut watchdog = PlaybackWatchdog::default();
    assert_eq!(watchdog.evaluate(0.0, 500, 400, 900), Healthy);
    assert_eq!(watchdog.evaluate(0.25, 10, 0, 0), Healthy);
    assert_eq!(watchdog.evaluate(0.5, 35, 0, 0), Suspect);
}
