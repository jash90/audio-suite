//! Playback detection with a confirm window. Port of the state logic in `AudioMonitor.swift`.
//!
//! A "started playing" edge is reported only after the output has stayed busy for
//! `confirm_seconds`. Without it a sub-second sound (the app's own pre-disconnect notification)
//! reads as playback and cancels the disconnect it announces.
//!
//! The platform part (CoreAudio `DeviceIsRunningSomewhere`, PipeWire node state, a loopback
//! level meter) is outside; it feeds `running` into [`PlaybackDetector::update`].

/// Whether the output is busy, from a level meter: [`SilenceCounter`] turns audio blocks into the
/// `running` input of [`PlaybackDetector`] for platforms without an "is running" property.
#[derive(Debug, Clone)]
pub struct SilenceCounter {
    /// Peak amplitude (0..1) at or below which a block counts as silent.
    pub peak_threshold: f32,
    /// Consecutive silent frames needed before the output counts as idle.
    pub hold_frames: u64,
    silent_frames: u64,
}

impl SilenceCounter {
    pub fn new(peak_threshold: f32, hold_frames: u64) -> Self {
        // Start "silent": no evidence of audio yet.
        Self { peak_threshold, hold_frames, silent_frames: hold_frames }
    }

    /// Feeds one block of mono-or-interleaved samples; returns `true` while the output is busy.
    pub fn push(&mut self, samples: &[f32], frames: u64) -> bool {
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if peak > self.peak_threshold {
            self.silent_frames = 0;
        } else {
            self.silent_frames = self.silent_frames.saturating_add(frames);
        }
        self.is_running()
    }

    pub fn is_running(&self) -> bool {
        self.silent_frames < self.hold_frames
    }
}

#[derive(Debug, Clone)]
pub struct PlaybackDetector {
    pub confirm_seconds: f64,
    is_playing: bool,
    has_emitted_initial: bool,
    confirm_deadline: Option<f64>,
}

impl PlaybackDetector {
    pub fn new(confirm_seconds: f64) -> Self {
        Self { confirm_seconds, is_playing: false, has_emitted_initial: false, confirm_deadline: None }
    }

    pub fn is_playing(&self) -> bool {
        self.is_playing
    }

    /// The default output device changed: the pending confirmation belongs to the old device.
    pub fn device_changed(&mut self) {
        self.confirm_deadline = None;
    }

    /// Call on every "running" property change and on every tick. `running` is `None` when the
    /// read failed (the state is then left alone). Returns the edge to forward, if any: the first
    /// call always reports the initial state, later calls only changes.
    pub fn update(&mut self, running: Option<bool>, now: f64) -> Option<bool> {
        let mut emitted = None;
        if let Some(deadline) = self.confirm_deadline {
            if now >= deadline {
                self.confirm_deadline = None;
                if running == Some(true) {
                    emitted = self.emit(true);
                }
            }
        }
        let running = match running {
            Some(r) => r,
            None => return emitted,
        };
        if running {
            if let Some(e) = self.started_running(now) {
                emitted = Some(e);
            }
        } else {
            self.confirm_deadline = None;
            if let Some(e) = self.emit(false) {
                emitted = Some(e);
            }
        }
        emitted
    }

    fn started_running(&mut self, now: f64) -> Option<bool> {
        if self.is_playing || self.confirm_deadline.is_some() {
            return None;
        }
        let delay = self.confirm_seconds.max(0.0);
        if delay <= 0.0 {
            return self.emit(true);
        }
        self.confirm_deadline = Some(now + delay);
        None
    }

    fn emit(&mut self, playing: bool) -> Option<bool> {
        if playing == self.is_playing && self.has_emitted_initial {
            return None;
        }
        self.is_playing = playing;
        self.has_emitted_initial = true;
        Some(playing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_is_reported_once() {
        let mut d = PlaybackDetector::new(6.0);
        assert_eq!(d.update(Some(false), 0.0), Some(false));
        assert_eq!(d.update(Some(false), 1.0), None);
    }

    #[test]
    fn playback_is_reported_only_after_confirm_window() {
        let mut d = PlaybackDetector::new(6.0);
        d.update(Some(false), 0.0);
        assert_eq!(d.update(Some(true), 10.0), None);
        assert_eq!(d.update(Some(true), 15.9), None);
        assert_eq!(d.update(Some(true), 16.0), Some(true));
        assert!(d.is_playing());
        assert_eq!(d.update(Some(true), 17.0), None);
    }

    #[test]
    fn blip_shorter_than_window_is_ignored() {
        let mut d = PlaybackDetector::new(6.0);
        d.update(Some(false), 0.0);
        assert_eq!(d.update(Some(true), 10.0), None);
        assert_eq!(d.update(Some(false), 10.5), None); // stopped before confirmation
        assert_eq!(d.update(Some(false), 30.0), None);
        assert!(!d.is_playing());
    }

    #[test]
    fn stop_after_confirmed_playback_is_reported_immediately() {
        let mut d = PlaybackDetector::new(6.0);
        d.update(Some(true), 0.0);
        d.update(Some(true), 6.0);
        assert_eq!(d.update(Some(false), 7.0), Some(false));
    }

    #[test]
    fn zero_confirm_window_reports_immediately() {
        let mut d = PlaybackDetector::new(0.0);
        assert_eq!(d.update(Some(true), 0.0), Some(true));
    }

    #[test]
    fn confirm_timer_dropping_out_when_device_stopped_at_expiry() {
        let mut d = PlaybackDetector::new(6.0);
        d.update(Some(false), 0.0);
        d.update(Some(true), 1.0);
        // The stop event was missed; at expiry the re-read says not running.
        assert_eq!(d.update(Some(false), 7.0), None);
        assert!(!d.is_playing());
    }

    #[test]
    fn device_change_cancels_pending_confirmation() {
        let mut d = PlaybackDetector::new(6.0);
        d.update(Some(false), 0.0);
        d.update(Some(true), 1.0);
        d.device_changed();
        // Past the old deadline, still running: a fresh window starts instead of an edge.
        assert_eq!(d.update(Some(true), 8.0), None);
        assert_eq!(d.update(Some(true), 14.0), Some(true));
    }

    #[test]
    fn failed_read_changes_nothing() {
        let mut d = PlaybackDetector::new(6.0);
        assert_eq!(d.update(None, 0.0), None);
        d.update(Some(true), 1.0);
        assert_eq!(d.update(None, 2.0), None);
        assert_eq!(d.update(Some(true), 7.0), Some(true));
    }

    #[test]
    fn silence_counter_holds_then_goes_idle() {
        let mut c = SilenceCounter::new(0.001, 48_000);
        assert!(!c.is_running());
        assert!(c.push(&[0.0, 0.5], 1));
        assert!(c.push(&[0.0; 24_000], 24_000));
        assert!(c.push(&[0.0; 23_998], 23_998)); // 47_998 silent frames, still held
        assert!(!c.push(&[0.0; 2], 2));
        assert!(c.push(&[0.2], 1)); // audio again
    }

    #[test]
    fn silence_counter_ignores_below_threshold_noise() {
        let mut c = SilenceCounter::new(0.01, 100);
        c.push(&[0.9], 1);
        assert!(!c.push(&[0.005; 200], 200));
    }
}
