//! Detects a playout path that has silently stopped consuming audio.
//!
//! Port of Swift `PlaybackWatchdog.swift`: pure value type, time and counters
//! passed in.

/// Detects a playout path that has silently stopped consuming audio: packets
/// keep arriving, but no frame has been played for `stall_seconds`. That is
/// the signature of an audio stream that was stopped behind the app's back
/// (device removed, route or configuration change, driver reset): the
/// network side keeps filling the jitter buffer while nothing pulls it.
///
/// Feed it the cumulative `received` / `played` counters of
/// `JitterBufferStats` and the render-callback count; call `evaluate`
/// periodically (every 250 ms is plenty); after acting on `Restart`, call
/// `record_restart` so the next attempt backs off.
///
/// A stall needs continuous evidence: it starts at the first evaluation in
/// which packets arrived but none was played, and ends as soon as a frame is
/// played or an evaluation sees no arrivals at all. Legitimate prebuffering
/// therefore never reaches the 1 s threshold. Restarts that do not bring
/// playback back are spaced out exponentially (1, 2, 4, … s, capped).
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackWatchdog {
    config: PlaybackWatchdogConfig,
    last_received: Option<usize>,
    last_played: usize,
    last_render_calls: usize,
    /// Render calls seen during the current stall.
    render_calls_during_stall: usize,
    stalled_since: Option<f64>,
    next_restart_allowed_at: f64,
    /// Restarts since playback last made progress; drives the backoff.
    consecutive_restarts: usize,
}

/// Thresholds of a `PlaybackWatchdog`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackWatchdogConfig {
    /// Packets arriving with no frame played for this long is a stall.
    pub stall_seconds: f64,
    /// Minimum spacing after the first restart; doubles per consecutive
    /// restart that did not bring playback back.
    pub initial_backoff_seconds: f64,
    /// Upper bound of the restart spacing.
    pub max_backoff_seconds: f64,
}

impl Default for PlaybackWatchdogConfig {
    fn default() -> Self {
        Self { stall_seconds: 1.0, initial_backoff_seconds: 1.0, max_backoff_seconds: 30.0 }
    }
}

/// Why the playout path is considered stalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallReason {
    /// The render callback is not being called: the output stream is stopped.
    RenderStopped,
    /// The render callback runs, but no packet reaches playout (e.g. every
    /// arrival is classified as late after a sender restart).
    NothingPlayable,
}

/// What the caller should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchdogVerdict {
    /// Frames are being played, or no packets are arriving.
    Healthy,
    /// Packets arrive but nothing has played for less than the threshold.
    Suspect,
    /// Stalled, but the previous restart is too recent to try again.
    BackingOff,
    /// Stalled past the threshold: restart the playout path.
    Restart(StallReason),
}

impl Default for PlaybackWatchdog {
    fn default() -> Self {
        Self::new(PlaybackWatchdogConfig::default())
    }
}

impl PlaybackWatchdog {
    pub fn new(config: PlaybackWatchdogConfig) -> Self {
        Self {
            config,
            last_received: None,
            last_played: 0,
            last_render_calls: 0,
            render_calls_during_stall: 0,
            stalled_since: None,
            next_restart_allowed_at: f64::NEG_INFINITY,
            consecutive_restarts: 0,
        }
    }

    pub fn config(&self) -> PlaybackWatchdogConfig {
        self.config
    }

    /// Restarts since playback last made progress.
    pub fn consecutive_restarts(&self) -> usize {
        self.consecutive_restarts
    }

    /// Feeds the current cumulative counters observed at `now` (seconds on a
    /// monotonic clock) and returns what the caller should do.
    pub fn evaluate(&mut self, now: f64, received: usize, played: usize, render_calls: usize) -> WatchdogVerdict {
        let previous_received = match self.last_received {
            Some(previous)
                if received >= previous && played >= self.last_played && render_calls >= self.last_render_calls =>
            {
                previous
            }
            _ => {
                // First sample, or the counters were reset: take a new baseline.
                self.last_received = Some(received);
                self.last_played = played;
                self.last_render_calls = render_calls;
                self.stalled_since = None;
                return WatchdogVerdict::Healthy;
            }
        };
        let arrived = received > previous_received;
        let progressed = played > self.last_played;
        let rendered = render_calls - self.last_render_calls;
        self.last_received = Some(received);
        self.last_played = played;
        self.last_render_calls = render_calls;

        if progressed {
            self.stalled_since = None;
            self.consecutive_restarts = 0;
            return WatchdogVerdict::Healthy;
        }
        if !arrived {
            // Nothing arriving and nothing playing: idle, not stalled.
            self.stalled_since = None;
            return WatchdogVerdict::Healthy;
        }
        let Some(since) = self.stalled_since else {
            self.stalled_since = Some(now);
            self.render_calls_during_stall = rendered;
            return WatchdogVerdict::Suspect;
        };
        self.render_calls_during_stall += rendered;
        if now - since < self.config.stall_seconds {
            return WatchdogVerdict::Suspect;
        }
        if now < self.next_restart_allowed_at {
            return WatchdogVerdict::BackingOff;
        }
        WatchdogVerdict::Restart(if self.render_calls_during_stall > 0 {
            StallReason::NothingPlayable
        } else {
            StallReason::RenderStopped
        })
    }

    /// Records that the caller restarted (or tried to restart) the playout
    /// path at `now`: the stall clock starts over and the next restart is
    /// allowed only after the current backoff.
    pub fn record_restart(&mut self, now: f64) {
        let backoff = (self.config.initial_backoff_seconds * 2f64.powi(self.consecutive_restarts as i32))
            .min(self.config.max_backoff_seconds);
        self.consecutive_restarts += 1;
        self.next_restart_allowed_at = now + backoff;
        self.stalled_since = None;
    }
}
