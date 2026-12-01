//! Idle/grace timer state machine. Port of `IdleController.swift`.
//!
//! Swift uses two `DispatchSourceTimer`s; here each timer is a deadline in clock seconds and the
//! host calls [`IdleController::tick`] (about once a second, or at [`next_deadline`]). Tests run
//! on a fake clock.
//!
//! Divergence from Swift: after the grace timer fires its handle is cleared. Swift left the fired
//! source in `graceTimer`, so a cancel tapped after the disconnect counted as "pending" and
//! started a snooze; here it does not.
//!
//! Divergence from Swift (found in the macOS live test, 2026-12-01): a device we disconnected is
//! "held" until playback is confirmed again. While held it is not monitored, so a self-reconnect
//! of worn headphones does not start a new countdown (Swift only delays the next countdown by the
//! reconnect cooldown, then disconnects again: an endless disconnect/reconnect loop).
//!
//! [`next_deadline`]: IdleController::next_deadline

use audio_io::Clock;

use crate::backend::{AppMonitor, BtBackend, BtDeviceInfo, Notifier};
use crate::settings::GlobalSettings;

pub struct IdleController<B, A, N, C> {
    bluetooth: B,
    apps: A,
    notifier: N,
    clock: C,
    pub settings: GlobalSettings,

    idle_deadline: Option<f64>,
    grace_deadline: Option<f64>,

    is_audio_playing: bool,
    idle_started_at: Option<f64>,
    current_idle_duration: f64,
    grace_started_at: Option<f64>,
    in_grace_period: bool,
    last_disconnect_at: Option<f64>,
    /// Addresses we disconnected; cleared when playback is confirmed.
    held_after_disconnect: Vec<String>,

    on_state_change: Option<Box<dyn FnMut() + Send>>,
}

impl<B: BtBackend, A: AppMonitor, N: Notifier, C: Clock> IdleController<B, A, N, C> {
    pub fn new(bluetooth: B, apps: A, notifier: N, clock: C, settings: GlobalSettings) -> Self {
        Self {
            bluetooth,
            apps,
            notifier,
            clock,
            settings,
            idle_deadline: None,
            grace_deadline: None,
            is_audio_playing: false,
            idle_started_at: None,
            current_idle_duration: 0.0,
            grace_started_at: None,
            in_grace_period: false,
            last_disconnect_at: None,
            held_after_disconnect: Vec::new(),
            on_state_change: None,
        }
    }

    pub fn set_on_state_change(&mut self, f: impl FnMut() + Send + 'static) {
        self.on_state_change = Some(Box::new(f));
    }

    pub fn is_audio_playing(&self) -> bool {
        self.is_audio_playing
    }
    pub fn in_grace_period(&self) -> bool {
        self.in_grace_period
    }
    pub fn idle_started_at(&self) -> Option<f64> {
        self.idle_started_at
    }
    pub fn current_idle_duration(&self) -> f64 {
        self.current_idle_duration
    }
    /// `true` while `address` was disconnected by us and no playback was confirmed since.
    pub fn is_held_after_disconnect(&self, address: &str) -> bool {
        self.held_after_disconnect.iter().any(|a| a == address)
    }
    pub fn backend(&self) -> &B {
        &self.bluetooth
    }

    /// Earliest pending deadline, so the host can sleep until then.
    pub fn next_deadline(&self) -> Option<f64> {
        match (self.idle_deadline, self.grace_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Fires every due timer.
    pub fn tick(&mut self) {
        let now = self.clock.now();
        if self.idle_deadline.is_some_and(|d| now >= d) {
            self.begin_grace_period();
        }
        if self.grace_deadline.is_some_and(|d| now >= d) {
            self.grace_deadline = None;
            self.disconnect_monitored_devices();
            self.in_grace_period = false;
            self.idle_started_at = None;
            self.grace_started_at = None;
            self.state_changed();
        }
    }

    pub fn audio_playback_changed(&mut self, is_playing: bool) {
        self.is_audio_playing = is_playing;
        if is_playing {
            self.held_after_disconnect.clear();
            self.stop_all_timers();
            self.idle_started_at = None;
            self.grace_started_at = None;
            self.notifier.clear_pending();
        } else {
            self.start_idle_timer_if_needed();
        }
        self.state_changed();
    }

    pub fn system_will_sleep(&mut self) {
        if self.settings.disconnect_on_sleep {
            self.disconnect_monitored_devices();
        } else if self.settings.pause_on_sleep {
            self.stop_all_timers();
            self.idle_started_at = None;
            self.grace_started_at = None;
            self.notifier.clear_pending();
        }
        self.state_changed();
    }

    pub fn system_did_wake(&mut self) {
        if !self.is_audio_playing {
            self.start_idle_timer_if_needed();
        }
        self.state_changed();
    }

    /// The user tapped cancel on the pre-disconnect notification (or in the menu).
    pub fn cancel_pending_disconnect(&mut self) {
        let was_pending = self.idle_deadline.is_some() || self.grace_deadline.is_some();
        self.stop_all_timers();
        self.notifier.clear_pending();
        if was_pending && !self.bluetooth.connected_audio_devices().is_empty() {
            let snooze = self.settings.snooze_on_cancel_seconds;
            self.idle_started_at = Some(self.clock.now());
            self.current_idle_duration = snooze;
            self.schedule_idle_fire(snooze);
        }
        self.state_changed();
    }

    pub fn force_disconnect_now(&mut self) {
        self.stop_all_timers();
        self.notifier.clear_pending();
        self.idle_started_at = None;
        self.grace_started_at = None;
        self.disconnect_monitored_devices();
        self.state_changed();
    }

    /// Settings changed or a device connected/dropped.
    pub fn recompute_monitored_state(&mut self) {
        if !self.is_audio_playing {
            self.start_idle_timer_if_needed();
        }
        self.state_changed();
    }

    pub fn monitored_connected_devices(&self) -> Vec<BtDeviceInfo> {
        self.bluetooth
            .connected_audio_devices()
            .into_iter()
            .filter(|d| self.settings.is_monitored(&d.address))
            .collect()
    }

    pub fn remaining_seconds_for_ui(&self) -> f64 {
        let now = self.clock.now();
        if self.in_grace_period {
            if let Some(g) = self.grace_started_at {
                return (self.settings.pre_disconnect_grace_seconds - (now - g)).max(0.0);
            }
        }
        match self.idle_started_at {
            Some(start) => (self.current_idle_duration - (now - start)).max(0.0),
            None => 0.0,
        }
    }

    fn state_changed(&mut self) {
        if let Some(f) = self.on_state_change.as_mut() {
            f();
        }
    }

    fn start_idle_timer_if_needed(&mut self) {
        self.stop_all_timers();
        self.idle_started_at = None;
        self.grace_started_at = None;

        let monitored: Vec<BtDeviceInfo> = self
            .monitored_connected_devices()
            .into_iter()
            .filter(|d| !self.is_held_after_disconnect(&d.address))
            .collect();
        if monitored.is_empty() {
            return;
        }
        if self.is_whitelisted_app_running() {
            return;
        }

        // The shortest per-device timeout wins.
        let configured = monitored
            .iter()
            .map(|d| self.settings.effective_timeout(&d.address))
            .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.min(t))))
            .unwrap_or(self.settings.global_timeout_seconds);
        // A device that came back right after a disconnect gets the cooldown as a floor, so an
        // auto-reconnect is not met with an immediate second disconnect.
        let timeout = configured.max(self.reconnect_cooldown_remaining());

        self.idle_started_at = Some(self.clock.now());
        self.current_idle_duration = timeout;
        self.schedule_idle_fire(timeout);
    }

    fn schedule_idle_fire(&mut self, after: f64) {
        self.idle_deadline = Some(self.clock.now() + after);
    }

    fn begin_grace_period(&mut self) {
        self.idle_deadline = None;

        if self.is_whitelisted_app_running() {
            self.start_idle_timer_if_needed();
            self.state_changed();
            return;
        }

        let grace = self.settings.pre_disconnect_grace_seconds;
        if grace <= 0.0 {
            self.disconnect_monitored_devices();
            self.idle_started_at = None;
            self.state_changed();
            return;
        }
        let now = self.clock.now();
        self.in_grace_period = true;
        self.grace_started_at = Some(now);
        if self.settings.notifications_enabled {
            let names: Vec<String> = self.monitored_connected_devices().into_iter().map(|d| d.name).collect();
            self.notifier.send_pre_disconnect(&names, grace, self.settings.notification_sound_enabled);
        }
        self.grace_deadline = Some(now + grace);
        self.state_changed();
    }

    fn disconnect_monitored_devices(&mut self) {
        self.notifier.clear_pending();
        let monitored = self.monitored_connected_devices();
        if monitored.is_empty() {
            return;
        }
        let mut disconnected_any = false;
        for d in &monitored {
            if self.bluetooth.disconnect(&d.address) {
                disconnected_any = true;
                if !self.is_held_after_disconnect(&d.address) {
                    self.held_after_disconnect.push(d.address.clone());
                }
            }
        }
        if disconnected_any {
            self.last_disconnect_at = Some(self.clock.now());
        }
    }

    fn is_whitelisted_app_running(&self) -> bool {
        let ids: Vec<String> = self.settings.whitelist_apps.iter().map(|a| a.bundle_id.clone()).collect();
        self.apps.is_any_running(&ids)
    }

    fn reconnect_cooldown_remaining(&self) -> f64 {
        match self.last_disconnect_at {
            Some(last) => (self.settings.reconnect_cooldown_seconds - (self.clock.now() - last)).max(0.0),
            None => 0.0,
        }
    }

    fn stop_all_timers(&mut self) {
        self.idle_deadline = None;
        self.grace_deadline = None;
        self.in_grace_period = false;
    }
}
