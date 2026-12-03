use super::*;
use crate::model::AudioProcess;
use crate::settings::MemoryAppSettingsStore;
use std::cell::RefCell;
use std::rc::Rc;

const OWN_PID: i32 = 999;
const PLAYER: &str = "org.example.player";
const BROWSER: &str = "org.example.browser";

#[derive(Default)]
struct World {
    snapshot: SystemSnapshot,
    created: Vec<TapRequest>,
    /// Every `create_tap` call, failed ones included: (key, output uid).
    attempts: Vec<(String, String)>,
    live: BTreeSet<String>,
    running: BTreeSet<String>,
    channels: BTreeMap<String, Arc<TapChannel>>,
    mute_calls: Vec<(String, bool)>,
    fail_snapshot: bool,
    fail_create: bool,
    fail_start: bool,
    fail_mute: bool,
}

type Shared = Rc<RefCell<World>>;

struct FakeSystem(Shared);

struct FakeTap {
    key: String,
    world: Shared,
}

impl TapControl for FakeTap {
    fn start(&mut self) -> Result<(), String> {
        let mut w = self.world.borrow_mut();
        if w.fail_start {
            return Err("start refused".into());
        }
        w.running.insert(self.key.clone());
        Ok(())
    }
    fn stop(&mut self) {
        self.world.borrow_mut().running.remove(&self.key);
    }
    fn set_mute_original(&mut self, mute: bool) -> Result<(), String> {
        let mut w = self.world.borrow_mut();
        w.mute_calls.push((self.key.clone(), mute));
        if w.fail_mute {
            Err("cannot change".into())
        } else {
            Ok(())
        }
    }
}

impl Drop for FakeTap {
    fn drop(&mut self) {
        let mut w = self.world.borrow_mut();
        w.live.remove(&self.key);
        w.running.remove(&self.key);
    }
}

impl AudioSystem for FakeSystem {
    type Tap = FakeTap;
    fn snapshot(&mut self) -> Result<SystemSnapshot, String> {
        let w = self.0.borrow();
        if w.fail_snapshot {
            return Err("audio system unavailable".into());
        }
        Ok(w.snapshot.clone())
    }
    fn running_output(&mut self, process_object: ObjectId) -> Option<bool> {
        let w = self.0.borrow();
        w.snapshot.processes.iter().find(|p| p.object_id == process_object).map(|p| p.running_output)
    }
    fn create_tap(&mut self, request: &TapRequest, channel: Arc<TapChannel>) -> Result<FakeTap, String> {
        let mut w = self.0.borrow_mut();
        w.attempts.push((request.key.clone(), request.output.uid.clone()));
        if w.fail_create {
            return Err("tap refused".into());
        }
        assert!(w.live.insert(request.key.clone()), "a second live tap for {}", request.key);
        w.created.push(request.clone());
        w.channels.insert(request.key.clone(), channel);
        Ok(FakeTap { key: request.key.clone(), world: Rc::clone(&self.0) })
    }
}

fn device(id: ObjectId, uid: &str, rate: f64) -> OutputDevice {
    OutputDevice { id, uid: uid.into(), name: uid.into(), sample_rate: rate, input_streams: Some(0) }
}

fn process(object_id: ObjectId, pid: i32, bundle: &str, running: bool) -> AudioProcess {
    AudioProcess {
        object_id,
        pid,
        bundle_id: Some(bundle.into()),
        executable: Some(format!("/Applications/{bundle}.app/Contents/MacOS/x")),
        running_output: running,
        output_devices: Vec::new(),
    }
}

fn world() -> Shared {
    Rc::new(RefCell::new(World {
        snapshot: SystemSnapshot {
            processes: vec![
                process(10, 100, PLAYER, true),
                process(20, 200, BROWSER, false),
                process(30, OWN_PID, "org.example.self", true),
            ],
            default_output: Some(1),
            devices: vec![device(1, "speakers", 48_000.0), device(2, "headphones", 44_100.0)],
        },
        ..World::default()
    }))
}

type TestMixer = Mixer<FakeSystem, MemoryAppSettingsStore>;

fn mixer(w: &Shared) -> (TestMixer, MemoryAppSettingsStore) {
    let store = MemoryAppSettingsStore::default();
    let mut m = Mixer::new(FakeSystem(Rc::clone(w)), store.clone(), OWN_PID);
    m.refresh(secs(0.0));
    (m, store)
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

/// The render callback ran: `frames` frames, with or without signal.
fn feed(w: &Shared, key: &str, frames: u64, signal: bool) {
    let channel = Arc::clone(&w.borrow().channels[key]);
    channel.record(frames, if signal { frames } else { 0 });
}

fn set_running(w: &Shared, bundle: &str, running: bool) {
    for p in &mut w.borrow_mut().snapshot.processes {
        if p.bundle_id.as_deref() == Some(bundle) {
            p.running_output = running;
        }
    }
}

#[test]
fn neutral_apps_are_never_tapped() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.poll(secs(0.1));
    assert!(w.borrow().created.is_empty());
    let view = m.view();
    assert_eq!(view.apps.len(), 1, "only the playing app is listed, never the own process");
    assert_eq!(view.apps[0].key, PLAYER);
    assert_eq!(view.apps[0].name, PLAYER);
    assert!(view.apps[0].playing && !view.apps[0].processing);
}

#[test]
fn a_changed_setting_taps_the_app_and_reset_releases_it() {
    let w = world();
    let (mut m, store) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(1.0)).unwrap();
    assert_eq!(w.borrow().live, BTreeSet::from([PLAYER.to_string()]));
    let request = w.borrow().created[0].clone();
    assert_eq!(request.process_objects, [10]);
    assert_eq!(request.output.uid, "speakers");
    assert!(w.borrow().running.contains(PLAYER), "the app plays, so IO starts at once");
    assert_eq!(store.saved.lock().unwrap()[PLAYER].volume, 0.5);
    assert_eq!(store.saved.lock().unwrap()[PLAYER].name.as_deref(), Some(PLAYER));

    m.reset(PLAYER, secs(2.0)).unwrap();
    assert!(w.borrow().live.is_empty(), "back to neutral: no tap");
    assert!(store.saved.lock().unwrap().is_empty());
}

#[test]
fn parameter_changes_reach_the_live_tap_without_a_rebuild() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(1.0)).unwrap();
    m.set_preset(PLAYER, "voice", secs(1.1)).unwrap();
    m.set_muted(PLAYER, true, secs(1.2)).unwrap();
    let channel = Arc::clone(&w.borrow().channels[PLAYER]);
    assert_eq!(channel.preset(), EqPreset::Voice);
    assert_eq!(channel.gain(), 0.0);
    m.set_muted(PLAYER, false, secs(1.3)).unwrap();
    assert!((channel.gain() - 0.25).abs() < 1e-6);
    assert_eq!(w.borrow().created.len(), 1);
    assert!(m.set_preset(PLAYER, "nope", secs(1.4)).is_err());
    assert!(m.set_volume(PLAYER, f32::NAN, secs(1.4)).is_err());
    assert!(m.set_volume("  ", 0.5, secs(1.4)).is_err());
}

#[test]
fn io_runs_only_while_the_app_plays_plus_the_linger() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_muted(BROWSER, true, secs(0.0)).unwrap();
    assert!(w.borrow().live.contains(BROWSER), "the tap exists while the app is alive");
    assert!(!w.borrow().running.contains(BROWSER), "but its IO waits for audio");

    set_running(&w, BROWSER, true);
    m.poll(secs(1.0));
    assert!(m.is_running(BROWSER));
    feed(&w, BROWSER, 512, false);

    set_running(&w, BROWSER, false);
    m.poll(secs(1.5));
    feed(&w, BROWSER, 512, false);
    m.poll(secs(3.0));
    feed(&w, BROWSER, 512, false);
    assert!(m.is_running(BROWSER), "still within the linger");
    m.poll(secs(1.0 + IDLE_LINGER.as_secs_f64() + 0.1));
    assert!(!m.is_running(BROWSER));
    assert!(w.borrow().live.contains(BROWSER), "stopping IO keeps the tap");
}

#[test]
fn the_probe_keeps_the_app_unmuted_until_audio_arrives() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_muted(PLAYER, true, secs(0.0)).unwrap();
    assert_eq!(m.access(), CaptureAccess::Unknown);
    assert!(!w.borrow().created[0].mute_original, "probing: the app keeps its own output");
    let channel = Arc::clone(&w.borrow().channels[PLAYER]);
    assert!(!channel.output_enabled(), "and the stage writes silence");
    assert!(!m.view().apps[0].processing);

    feed(&w, PLAYER, 480, true);
    m.poll(secs(0.1));
    assert_eq!(m.access(), CaptureAccess::Granted);
    assert_eq!(w.borrow().mute_calls, [(PLAYER.to_string(), true)]);
    assert!(channel.output_enabled());
    assert!(m.view().apps[0].processing);

    // Taps made after the grant mute at once.
    set_running(&w, BROWSER, true);
    m.set_volume(BROWSER, 0.3, secs(0.2)).unwrap();
    let browser = w.borrow().created.iter().find(|r| r.key == BROWSER).cloned().unwrap();
    assert!(browser.mute_original);
    assert!(w.borrow().channels[BROWSER].output_enabled());
}

#[test]
fn a_tap_that_cannot_switch_to_muting_is_rebuilt_muted() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    w.borrow_mut().fail_mute = true;
    feed(&w, PLAYER, 480, true);
    m.poll(secs(0.1));
    assert!(w.borrow().live.is_empty());
    m.refresh(secs(1.0));
    let created = w.borrow().created.clone();
    assert_eq!(created.len(), 2);
    assert!(created[1].mute_original);
}

#[test]
fn only_silence_while_probing_stops_tapping_until_retry() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_muted(PLAYER, true, secs(0.0)).unwrap();
    let rate = 48_000u64;
    let mut t = 0.0;
    while m.access() == CaptureAccess::Unknown && t < 20.0 {
        feed(&w, PLAYER, rate / 20, false);
        t += 0.05;
        m.poll(secs(t));
    }
    assert_eq!(m.access(), CaptureAccess::NoAudio);
    assert!((t - PROBE_TIMEOUT.as_secs_f64()).abs() < 0.2, "gave up after {t} s");
    assert!(w.borrow().live.is_empty(), "every tap is released");
    let view = m.view();
    assert_eq!(view.notice.as_deref(), Some(NO_AUDIO_NOTICE));
    assert!(view.needs_retry);
    m.refresh(secs(t + 30.0));
    assert!(w.borrow().live.is_empty(), "no new taps without a retry");

    m.retry(secs(t + 31.0));
    assert_eq!(m.access(), CaptureAccess::Unknown);
    assert!(w.borrow().live.contains(PLAYER));
    assert!(!m.view().needs_retry);
}

#[test]
fn an_output_change_rebuilds_the_tap_on_the_new_device() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    w.borrow_mut().snapshot.default_output = Some(2);
    m.refresh(secs(1.0));
    let created = w.borrow().created.clone();
    assert_eq!(created.len(), 2);
    assert_eq!(created[1].output.uid, "headphones");
    assert_eq!(w.borrow().live.len(), 1, "the old tap was destroyed first");

    // A sample-rate change of the same device is a rebuild too.
    w.borrow_mut().snapshot.devices[1].sample_rate = 48_000.0;
    m.refresh(secs(2.0));
    assert_eq!(w.borrow().created.len(), 3);

    // An app pinned to a device keeps that device whatever the default is.
    w.borrow_mut().snapshot.processes[0].output_devices = vec![1];
    m.refresh(secs(3.0));
    assert_eq!(w.borrow().created.last().unwrap().output.uid, "speakers");

    // No output at all: no tap.
    w.borrow_mut().snapshot.processes[0].output_devices.clear();
    w.borrow_mut().snapshot.default_output = None;
    m.refresh(secs(4.0));
    assert!(w.borrow().live.is_empty());
}

#[test]
fn a_new_process_object_rebuilds_and_quitting_releases() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(BROWSER, 0.5, secs(0.0)).unwrap();
    w.borrow_mut().snapshot.processes.push(process(21, 201, BROWSER, true));
    m.refresh(secs(1.0));
    assert_eq!(w.borrow().created.last().unwrap().process_objects, [20, 21]);
    assert_eq!(w.borrow().live.len(), 1);

    w.borrow_mut().snapshot.processes.retain(|p| p.bundle_id.as_deref() != Some(BROWSER));
    m.refresh(secs(2.0));
    assert!(w.borrow().live.is_empty());
    assert!(m.view().apps.iter().all(|a| a.key != BROWSER), "a quit app leaves the list");
    assert_eq!(m.settings(BROWSER).volume, 0.5, "its settings stay for the next launch");
}

#[test]
fn failed_taps_show_an_error_and_are_retried_later() {
    let w = world();
    let (mut m, _) = mixer(&w);
    w.borrow_mut().fail_create = true;
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    let row = m.view().apps.into_iter().find(|a| a.key == PLAYER).unwrap();
    assert!(row.error.unwrap().contains("tap refused"));
    assert!(m.view().needs_retry);

    w.borrow_mut().fail_create = false;
    m.refresh(secs(1.0));
    assert!(w.borrow().live.is_empty(), "not retried at once");
    m.refresh(secs(RETRY_AFTER.as_secs_f64() + 0.5));
    assert!(w.borrow().live.contains(PLAYER));
    assert!(m.view().apps[0].error.is_none());
}

#[test]
fn a_tap_that_cannot_start_is_released() {
    let w = world();
    let (mut m, _) = mixer(&w);
    w.borrow_mut().fail_start = true;
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    assert!(w.borrow().live.is_empty(), "the app gets its own output back");
    assert!(m.view().apps[0].error.as_deref().unwrap().contains("start refused"));
    w.borrow_mut().fail_start = false;
    m.retry(secs(0.5));
    assert!(w.borrow().running.contains(PLAYER));
}

#[test]
fn the_watchdog_releases_a_tap_whose_callbacks_stop() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    feed(&w, PLAYER, 480, true);
    m.poll(secs(0.5));
    m.poll(secs(1.0));
    assert!(w.borrow().live.contains(PLAYER), "callbacks moved at 0.5 s");
    m.poll(secs(0.5 + WATCHDOG.as_secs_f64() + 0.1));
    assert!(w.borrow().live.is_empty());
    assert!(m.view().apps[0].error.as_deref().unwrap().contains("stopped flowing"));
}

#[test]
fn shutdown_releases_every_tap_and_keeps_settings() {
    let w = world();
    let (mut m, store) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    m.set_muted(BROWSER, true, secs(0.0)).unwrap();
    assert_eq!(w.borrow().live.len(), 2);
    m.shutdown();
    assert!(w.borrow().live.is_empty());
    assert_eq!(store.saved.lock().unwrap().len(), 2);
}

#[test]
fn stored_settings_apply_when_the_app_shows_up() {
    let w = world();
    let store = MemoryAppSettingsStore::default();
    store
        .saved
        .lock()
        .unwrap()
        .insert(BROWSER.to_string(), AppSettings { preset: EqPreset::Loudness, ..AppSettings::default() });
    let mut m = Mixer::new(FakeSystem(Rc::clone(&w)), store, OWN_PID);
    m.refresh(secs(0.0));
    assert!(w.borrow().live.contains(BROWSER));
    assert_eq!(w.borrow().channels[BROWSER].preset(), EqPreset::Loudness);
    let row = m.view().apps.into_iter().find(|a| a.key == BROWSER).unwrap();
    assert_eq!(row.preset, "loudness");
}

#[test]
fn errors_of_the_system_and_the_store_are_shown() {
    let w = world();
    let store = MemoryAppSettingsStore { fail_with: Some("disk full".into()), ..MemoryAppSettingsStore::default() };
    let mut m = Mixer::new(FakeSystem(Rc::clone(&w)), store, OWN_PID);
    m.refresh(secs(0.0));
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    assert_eq!(m.view().notice.as_deref(), Some("disk full"));
    w.borrow_mut().fail_snapshot = true;
    m.refresh(secs(1.0));
    assert_eq!(m.view().notice.as_deref(), Some("audio system unavailable"));
    assert!(w.borrow().live.contains(PLAYER), "a failed reading keeps the taps");
}

#[test]
fn the_list_is_sorted_and_keeps_apps_seen_playing() {
    let w = world();
    w.borrow_mut().snapshot.processes.push(process(40, 400, "org.example.Alpha", true));
    let (mut m, _) = mixer(&w);
    let names: Vec<String> = m.view().apps.into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["org.example.Alpha", "org.example.player"]);
    set_running(&w, PLAYER, false);
    m.refresh(secs(1.0));
    assert!(m.view().apps.iter().any(|a| a.key == PLAYER && !a.playing), "a paused app stays listed");
    let view = m.view();
    assert_eq!(view.presets.len(), EqPreset::ALL.len());
    assert!(view.supported);
}

/// A headset (output and microphone as one device): refused before any tap exists, so the app
/// is never muted for it and nothing is created again every `RETRY_AFTER` while it stays the
/// output. Review finding on PR 26: the check used to run after a muted tap existed.
#[test]
fn an_output_with_a_microphone_is_refused_before_any_tap_exists() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    feed(&w, PLAYER, 480, true);
    m.poll(secs(0.1));
    assert_eq!(m.access(), CaptureAccess::Granted, "taps made from now on mute the app at creation");

    let headset = OutputDevice { input_streams: Some(1), ..device(3, "headset", 48_000.0) };
    w.borrow_mut().snapshot.devices.push(headset);
    w.borrow_mut().snapshot.default_output = Some(3);
    let mut t = 1.0;
    while t < 3.0 * RETRY_AFTER.as_secs_f64() + 1.0 {
        m.refresh(secs(t));
        m.poll(secs(t + 0.5));
        t += 1.0;
    }
    m.set_preset(PLAYER, "voice", secs(t)).unwrap();
    m.retry(secs(t + 0.1));
    let on_headset = w.borrow().attempts.iter().filter(|(_, uid)| uid == "headset").count();
    assert_eq!(on_headset, 0, "no tap is ever made for the headset, so the app is never muted for it");
    assert!(w.borrow().live.is_empty(), "the speakers' tap is gone: the app plays untouched");
    let view = m.view();
    let row = view.apps.iter().find(|a| a.key == PLAYER).unwrap();
    assert!(row.error.as_deref().unwrap().contains("microphone of its own"));
    assert!(!row.processing);
    assert!(!view.needs_retry, "Retry cannot help; another output does");

    // An output whose inputs could not be read is refused too.
    w.borrow_mut().snapshot.devices[2].input_streams = None;
    m.refresh(secs(t + 1.0));
    assert!(w.borrow().attempts.iter().all(|(_, uid)| uid != "headset"));
    assert!(m.view().apps[0].error.as_deref().unwrap().contains("could not read"));

    // Back on the speakers the app is processed again, muted at once.
    w.borrow_mut().snapshot.default_output = Some(1);
    m.refresh(secs(t + 2.0));
    assert!(w.borrow().live.contains(PLAYER));
    assert!(w.borrow().created.last().unwrap().mute_original);
    assert!(m.view().apps[0].error.is_none());
}

/// A device that gains input streams under the same UID and rate drops its tap.
#[test]
fn a_tap_is_dropped_when_its_output_gains_a_microphone() {
    let w = world();
    let (mut m, _) = mixer(&w);
    m.set_volume(PLAYER, 0.5, secs(0.0)).unwrap();
    assert!(w.borrow().live.contains(PLAYER));
    w.borrow_mut().snapshot.devices[0].input_streams = Some(1);
    m.refresh(secs(1.0));
    assert!(w.borrow().live.is_empty());
    assert_eq!(w.borrow().attempts.len(), 1);
}
