//! Behaviour tests for `IdleController` on a virtual clock. The Swift source has no tests for this
//! logic; each case pins one branch of `IdleController.swift` (name says which).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use audio_io::Clock;
use bt_idle::{AppMonitor, AppRule, BtBackend, BtDeviceInfo, DeviceSettings, GlobalSettings, IdleController, Notifier};

#[derive(Clone, Default)]
struct FakeClock(Arc<Mutex<f64>>);
impl FakeClock {
    fn advance(&self, s: f64) {
        *self.0.lock().unwrap() += s;
    }
}
impl Clock for FakeClock {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap()
    }
}

#[derive(Default)]
struct BtState {
    connected: RefCell<Vec<BtDeviceInfo>>,
    disconnects: RefCell<Vec<String>>,
    refuse: Cell<bool>,
}
#[derive(Clone, Default)]
struct FakeBt(Rc<BtState>);
impl BtBackend for FakeBt {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.0.connected.borrow().clone()
    }
    fn disconnect(&self, address: &str) -> bool {
        self.0.disconnects.borrow_mut().push(address.to_string());
        if self.0.refuse.get() {
            return false;
        }
        self.0.connected.borrow_mut().retain(|d| d.address != address);
        true
    }
}

#[derive(Clone, Default)]
struct FakeApps(Rc<RefCell<Vec<String>>>);
impl AppMonitor for FakeApps {
    fn is_any_running(&self, ids: &[String]) -> bool {
        ids.iter().any(|i| self.0.borrow().contains(i))
    }
}

#[derive(Default)]
struct NoteState {
    sent: RefCell<Vec<(Vec<String>, f64, bool)>>,
    clears: Cell<u32>,
}
#[derive(Clone, Default)]
struct FakeNotifier(Rc<NoteState>);
impl Notifier for FakeNotifier {
    fn send_pre_disconnect(&self, names: &[String], grace: f64, sound: bool) {
        self.0.sent.borrow_mut().push((names.to_vec(), grace, sound));
    }
    fn clear_pending(&self) {
        self.0.clears.set(self.0.clears.get() + 1);
    }
}

struct Rig {
    c: IdleController<FakeBt, FakeApps, FakeNotifier, FakeClock>,
    clock: FakeClock,
    bt: FakeBt,
    apps: FakeApps,
    notes: FakeNotifier,
}

fn dev(addr: &str) -> BtDeviceInfo {
    BtDeviceInfo { address: addr.into(), name: format!("N-{addr}"), is_connected: true }
}

fn rig(settings: GlobalSettings, devices: &[&str]) -> Rig {
    let clock = FakeClock::default();
    let bt = FakeBt::default();
    *bt.0.connected.borrow_mut() = devices.iter().map(|a| dev(a)).collect();
    let apps = FakeApps::default();
    let notes = FakeNotifier::default();
    let c = IdleController::new(bt.clone(), apps.clone(), notes.clone(), clock.clone(), settings);
    Rig { c, clock, bt, apps, notes }
}

fn settings(timeout: f64, grace: f64) -> GlobalSettings {
    GlobalSettings { global_timeout_seconds: timeout, pre_disconnect_grace_seconds: grace, ..GlobalSettings::default() }
}

impl Rig {
    fn run(&mut self, seconds: f64) {
        self.clock.advance(seconds);
        self.c.tick();
    }
    fn disconnects(&self) -> Vec<String> {
        self.bt.0.disconnects.borrow().clone()
    }
}

#[test]
fn silence_past_timeout_and_grace_disconnects() {
    let mut r = rig(settings(600.0, 30.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(599.0);
    assert!(r.disconnects().is_empty() && !r.c.in_grace_period());
    r.run(1.0);
    assert!(r.c.in_grace_period());
    assert_eq!(*r.notes.0.sent.borrow(), vec![(vec!["N-a".to_string()], 30.0, false)]);
    r.run(29.0);
    assert!(r.disconnects().is_empty());
    r.run(1.0);
    assert_eq!(r.disconnects(), vec!["a"]);
    assert!(!r.c.in_grace_period() && r.c.idle_started_at().is_none());
}

#[test]
fn playback_resuming_clears_timer_and_grace() {
    let mut r = rig(settings(60.0, 30.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(70.0);
    assert!(r.c.in_grace_period());
    let clears = r.notes.0.clears.get();
    r.c.audio_playback_changed(true);
    assert!(!r.c.in_grace_period() && r.c.idle_started_at().is_none());
    assert!(r.notes.0.clears.get() > clears);
    r.run(1000.0);
    assert!(r.disconnects().is_empty());
}

#[test]
fn zero_grace_disconnects_at_timeout_without_notification() {
    let mut r = rig(settings(60.0, 0.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(60.0);
    assert_eq!(r.disconnects(), vec!["a"]);
    assert!(r.notes.0.sent.borrow().is_empty());
}

#[test]
fn notifications_disabled_still_disconnects_after_grace() {
    let mut s = settings(60.0, 10.0);
    s.notifications_enabled = false;
    let mut r = rig(s, &["a"]);
    r.c.audio_playback_changed(false);
    r.run(60.0);
    assert!(r.notes.0.sent.borrow().is_empty());
    r.run(10.0);
    assert_eq!(r.disconnects(), vec!["a"]);
}

#[test]
fn shortest_per_device_timeout_wins_and_disabled_device_is_left_alone() {
    let mut s = settings(600.0, 0.0);
    s.devices = vec![
        DeviceSettings { address: "a".into(), name: "a".into(), enabled: true, custom_timeout_seconds: Some(120.0) },
        DeviceSettings { address: "b".into(), name: "b".into(), enabled: false, custom_timeout_seconds: Some(10.0) },
    ];
    let mut r = rig(s, &["a", "b", "c"]);
    r.c.audio_playback_changed(false);
    assert_eq!(r.c.current_idle_duration(), 120.0); // b is excluded, so its 10 s does not count
    r.run(120.0);
    let mut d = r.disconnects();
    d.sort();
    assert_eq!(d, vec!["a", "c"]);
}

#[test]
fn no_monitored_device_means_no_timer() {
    let mut r = rig(settings(60.0, 0.0), &[]);
    r.c.audio_playback_changed(false);
    assert!(r.c.idle_started_at().is_none() && r.c.next_deadline().is_none());
}

#[test]
fn whitelisted_app_suppresses_timer_at_start() {
    let mut s = settings(60.0, 0.0);
    s.whitelist_apps = vec![AppRule { bundle_id: "com.x".into(), display_name: "X".into() }];
    let mut r = rig(s, &["a"]);
    r.apps.0.borrow_mut().push("com.x".into());
    r.c.audio_playback_changed(false);
    assert!(r.c.idle_started_at().is_none());
    r.run(1000.0);
    assert!(r.disconnects().is_empty());
}

#[test]
fn whitelisted_app_starting_during_countdown_aborts_and_restarts_the_timer() {
    let mut s = settings(60.0, 0.0);
    s.whitelist_apps = vec![AppRule { bundle_id: "com.x".into(), display_name: "X".into() }];
    let mut r = rig(s, &["a"]);
    r.c.audio_playback_changed(false);
    r.run(30.0);
    r.apps.0.borrow_mut().push("com.x".into());
    r.run(30.0);
    assert!(r.disconnects().is_empty());
    assert!(r.c.idle_started_at().is_none()); // restart found the app and suppressed
    r.apps.0.borrow_mut().clear();
    r.c.recompute_monitored_state();
    r.run(60.0);
    assert_eq!(r.disconnects(), vec!["a"]);
}

#[test]
fn cancel_during_grace_snoozes_for_configured_time() {
    let mut s = settings(60.0, 30.0);
    s.snooze_on_cancel_seconds = 300.0;
    let mut r = rig(s, &["a"]);
    r.c.audio_playback_changed(false);
    r.run(60.0);
    assert!(r.c.in_grace_period());
    r.c.cancel_pending_disconnect();
    assert!(!r.c.in_grace_period());
    assert_eq!(r.c.current_idle_duration(), 300.0);
    r.run(299.0);
    assert!(!r.c.in_grace_period());
    r.run(1.0);
    assert!(r.c.in_grace_period()); // snooze over: grace again
    r.run(30.0);
    assert_eq!(r.disconnects(), vec!["a"]);
}

#[test]
fn cancel_with_nothing_pending_does_not_snooze() {
    let mut r = rig(settings(60.0, 30.0), &["a"]);
    r.c.audio_playback_changed(true);
    r.c.cancel_pending_disconnect();
    assert!(r.c.idle_started_at().is_none() && r.c.next_deadline().is_none());
}

#[test]
fn cancel_after_the_disconnect_fired_does_not_snooze() {
    let mut r = rig(settings(60.0, 10.0), &["a"]);
    r.bt.0.refuse.set(true); // device stays connected
    r.c.audio_playback_changed(false);
    r.run(60.0);
    r.run(10.0);
    assert_eq!(r.disconnects(), vec!["a"]);
    r.c.cancel_pending_disconnect(); // diverges from Swift on purpose, see controller.rs
    assert!(r.c.next_deadline().is_none());
}

#[test]
fn self_reconnect_after_our_disconnect_does_not_start_a_countdown() {
    let mut r = rig(settings(10.0, 0.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(10.0);
    assert_eq!(r.disconnects(), vec!["a"]);
    assert!(r.c.is_held_after_disconnect("a"));
    r.run(8.0);
    r.bt.0.connected.borrow_mut().push(dev("a")); // worn headphones reconnect by themselves
    r.c.recompute_monitored_state();
    assert!(r.c.idle_started_at().is_none() && r.c.next_deadline().is_none());
    r.run(10_000.0);
    assert_eq!(r.disconnects().len(), 1); // no second disconnect, no loop
}

#[test]
fn playback_after_reconnect_resumes_the_normal_countdown() {
    let mut s = settings(10.0, 0.0);
    s.reconnect_cooldown_seconds = 60.0;
    let mut r = rig(s, &["a"]);
    r.c.audio_playback_changed(false);
    r.run(10.0);
    r.run(5.0);
    r.bt.0.connected.borrow_mut().push(dev("a"));
    r.c.recompute_monitored_state();
    assert!(r.c.next_deadline().is_none());
    r.c.audio_playback_changed(true); // playback confirmed again
    assert!(!r.c.is_held_after_disconnect("a"));
    r.run(1.0);
    r.c.audio_playback_changed(false);
    // the cooldown (60 s since the disconnect, 6 s gone) still floors the timeout
    assert_eq!(r.c.current_idle_duration(), 54.0);
    r.run(53.0);
    assert_eq!(r.disconnects().len(), 1);
    r.run(1.0);
    assert_eq!(r.disconnects().len(), 2);
}

#[test]
fn user_reconnect_followed_by_playback_behaves_normally() {
    let mut r = rig(settings(10.0, 0.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(10.0);
    r.run(600.0);
    r.bt.0.connected.borrow_mut().push(dev("a")); // the user reconnects on purpose
    r.c.recompute_monitored_state();
    assert!(r.c.next_deadline().is_none()); // nothing yet: no playback to prove intent
    r.c.audio_playback_changed(true);
    r.c.audio_playback_changed(false);
    assert_eq!(r.c.current_idle_duration(), 10.0);
    r.run(10.0);
    assert_eq!(r.disconnects().len(), 2);
}

#[test]
fn failed_disconnect_does_not_hold_the_device() {
    let mut r = rig(settings(10.0, 0.0), &["a"]);
    r.bt.0.refuse.set(true);
    r.c.audio_playback_changed(false);
    r.run(10.0);
    assert!(!r.c.is_held_after_disconnect("a"));
    r.c.recompute_monitored_state();
    assert!(r.c.next_deadline().is_some());
}

#[test]
fn failed_disconnect_does_not_start_cooldown() {
    let mut s = settings(10.0, 0.0);
    s.reconnect_cooldown_seconds = 60.0;
    let mut r = rig(s, &["a"]);
    r.bt.0.refuse.set(true);
    r.c.audio_playback_changed(false);
    r.run(10.0);
    r.c.recompute_monitored_state();
    assert_eq!(r.c.current_idle_duration(), 10.0);
}

#[test]
fn sleep_pauses_timers_by_default_and_wake_restarts_them() {
    let mut r = rig(settings(60.0, 0.0), &["a"]);
    r.c.audio_playback_changed(false);
    r.run(30.0);
    r.c.system_will_sleep();
    assert!(r.c.idle_started_at().is_none() && r.c.next_deadline().is_none());
    r.run(1000.0);
    assert!(r.disconnects().is_empty());
    r.c.system_did_wake();
    assert_eq!(r.c.current_idle_duration(), 60.0);
    r.run(60.0);
    assert_eq!(r.disconnects(), vec!["a"]);
}

#[test]
fn sleep_can_disconnect_immediately() {
    let mut s = settings(600.0, 30.0);
    s.disconnect_on_sleep = true;
    let mut r = rig(s, &["a"]);
    r.c.system_will_sleep();
    assert_eq!(r.disconnects(), vec!["a"]);
}

#[test]
fn sleep_with_pause_disabled_leaves_timers_running() {
    let mut s = settings(60.0, 0.0);
    s.pause_on_sleep = false;
    let mut r = rig(s, &["a"]);
    r.c.audio_playback_changed(false);
    r.c.system_will_sleep();
    assert!(r.c.next_deadline().is_some());
}

#[test]
fn wake_while_playing_does_not_start_timer() {
    let mut r = rig(settings(60.0, 0.0), &["a"]);
    r.c.audio_playback_changed(true);
    r.c.system_did_wake();
    assert!(r.c.next_deadline().is_none());
}

#[test]
fn force_disconnect_now_skips_grace() {
    let mut r = rig(settings(600.0, 30.0), &["a", "b"]);
    r.c.audio_playback_changed(false);
    r.c.force_disconnect_now();
    assert_eq!(r.disconnects().len(), 2);
    assert!(r.c.next_deadline().is_none() && r.c.idle_started_at().is_none());
}

#[test]
fn remaining_seconds_counts_idle_then_grace() {
    let mut r = rig(settings(100.0, 30.0), &["a"]);
    assert_eq!(r.c.remaining_seconds_for_ui(), 0.0);
    r.c.audio_playback_changed(false);
    r.clock.advance(40.0);
    assert_eq!(r.c.remaining_seconds_for_ui(), 60.0);
    r.run(60.0);
    assert!(r.c.in_grace_period());
    r.clock.advance(10.0);
    assert_eq!(r.c.remaining_seconds_for_ui(), 20.0);
}

#[test]
fn device_connecting_while_silent_arms_the_timer() {
    let mut r = rig(settings(60.0, 0.0), &[]);
    r.c.audio_playback_changed(false);
    assert!(r.c.next_deadline().is_none());
    r.bt.0.connected.borrow_mut().push(dev("a"));
    r.c.recompute_monitored_state();
    assert!(r.c.next_deadline().is_some());
}

#[test]
fn state_change_callback_fires_on_events() {
    let mut r = rig(settings(60.0, 0.0), &["a"]);
    let n = Arc::new(Mutex::new(0u32));
    let n2 = n.clone();
    r.c.set_on_state_change(move || *n2.lock().unwrap() += 1);
    r.c.audio_playback_changed(false);
    r.run(60.0);
    assert!(*n.lock().unwrap() >= 2);
}
