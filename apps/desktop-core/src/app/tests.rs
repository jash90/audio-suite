use std::io;
use std::sync::{Arc, Mutex};

use bridge_engine::sender_service::SenderStatus;
use bridge_proto::selection::LivenessState;

use super::*;
use crate::engine::{ReceiverSnapshot, SenderSnapshot};
use crate::model::{CaptureDevice, DeviceKind, MacEntry};

/// Records every call; holds the sender / receiver "running" state.
#[derive(Default)]
struct FakeEngine {
    calls: Vec<String>,
    sender: Option<SenderSnapshot>,
    receiver: Option<ReceiverSnapshot>,
    fail_start: Option<String>,
    device_scans: std::cell::Cell<usize>,
    mac_scans: usize,
    missing_device: bool,
}

impl Engine for FakeEngine {
    fn capture_devices(&self) -> Vec<CaptureDevice> {
        self.device_scans.set(self.device_scans.get() + 1);
        if self.missing_device {
            return vec![CaptureDevice { name: "Built-in Microphone".into(), kind: DeviceKind::Input, bridge: false }];
        }
        vec![
            CaptureDevice { name: "Built-in Microphone".into(), kind: DeviceKind::Input, bridge: false },
            CaptureDevice { name: "iPhone (Mac Audio Bridge)".into(), kind: DeviceKind::Output, bridge: true },
        ]
    }
    fn macs(&mut self) -> Vec<MacEntry> {
        self.mac_scans += 1;
        vec![MacEntry { name: "Studio".into(), this_computer: false }]
    }
    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String> {
        self.calls.push(format!("start_sender {request:?}"));
        if let Some(error) = &self.fail_start {
            return Err(error.clone());
        }
        let status = SenderStatus { name: "Desk".into(), quality: request.quality, volume: request.volume, ..Default::default() };
        self.sender = Some(SenderSnapshot {
            status,
            device_label: request.device.unwrap_or_else(|| "Default".into()),
            ..Default::default()
        });
        Ok(())
    }
    fn stop_sender(&mut self) {
        self.calls.push("stop_sender".into());
        self.sender = None;
    }
    fn sender_command(&mut self, command: LocalCommand) {
        self.calls.push(format!("sender_command {command:?}"));
    }
    fn sender_snapshot(&mut self) -> Option<SenderSnapshot> {
        self.sender.clone()
    }
    fn start_receiver(&mut self, request: ReceiverRequest) -> Result<(), String> {
        self.calls.push(format!("start_receiver {request:?}"));
        self.receiver = Some(ReceiverSnapshot { mac: request.mac, ..Default::default() });
        Ok(())
    }
    fn stop_receiver(&mut self) {
        self.calls.push("stop_receiver".into());
        self.receiver = None;
    }
    fn set_receiver_volume(&mut self, volume: f32) {
        self.calls.push(format!("set_receiver_volume {volume}"));
    }
    fn receiver_snapshot(&mut self) -> Option<ReceiverSnapshot> {
        self.receiver.clone()
    }
}

/// Settings in memory; the last save is visible through the shared slot.
#[derive(Clone, Default)]
struct MemoryStore {
    saved: Arc<Mutex<Option<Settings>>>,
    initial: Settings,
}

impl SettingsStore for MemoryStore {
    fn load(&self) -> Settings {
        self.saved.lock().unwrap().clone().unwrap_or_else(|| self.initial.clone())
    }
    fn save(&self, settings: &Settings) -> io::Result<()> {
        *self.saved.lock().unwrap() = Some(settings.clone());
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeLogin {
    enabled: Arc<Mutex<Vec<bool>>>,
    fail: bool,
}

impl LoginItem for FakeLogin {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        if self.fail {
            return Err("not allowed".into());
        }
        self.enabled.lock().unwrap().push(enabled);
        Ok(())
    }
}

type Core = AppCore<FakeEngine, MemoryStore, FakeLogin>;

fn core() -> (Core, MemoryStore, FakeLogin) {
    let store = MemoryStore::default();
    let login = FakeLogin::default();
    (AppCore::new(FakeEngine::default(), store.clone(), login.clone()), store, login)
}

fn saved(store: &MemoryStore) -> Settings {
    store.saved.lock().unwrap().clone().expect("saved")
}

#[test]
fn nothing_starts_on_its_own() {
    let (mut core, store, login) = core();
    let state = core.state();
    assert!(core.engine().calls.is_empty(), "no engine start: {:?}", core.engine().calls);
    assert!(!state.sender.running && !state.receiver.running);
    assert!(login.enabled.lock().unwrap().is_empty(), "login item untouched");
    assert!(store.saved.lock().unwrap().is_none(), "nothing written");
    assert_eq!(state.qualities.len(), 4);
    assert_eq!(state.latencies.len(), 3);
    assert_eq!(state.capture_devices.len(), 2);
    assert_eq!(state.receiver.macs[0].name, "Studio");
}

#[test]
fn start_sending_uses_and_persists_the_settings() {
    let (mut core, store, _) = core();
    core.set_quality("pcm").unwrap();
    core.set_sender_volume(0.4).unwrap();
    core.select_receiver(Some("Phone ABCD".into())).unwrap();
    assert!(core.engine().calls.is_empty(), "settings alone start nothing");
    let state = core.start_sending(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    assert_eq!(
        core.engine().calls,
        [format!(
            "start_sender {:?}",
            SenderRequest {
                device: Some("iPhone (Mac Audio Bridge)".into()),
                quality: StreamQuality::Pcm,
                volume: 0.4,
                receiver: Some("Phone ABCD".into()),
            }
        )]
    );
    assert!(state.sender.running);
    assert_eq!(state.sender.device, "iPhone (Mac Audio Bridge)");
    assert_eq!(saved(&store).sender_device.as_deref(), Some("iPhone (Mac Audio Bridge)"));
}

#[test]
fn live_changes_go_to_the_running_sender() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    core.set_sender_volume(2.0).unwrap();
    core.set_sender_muted(true).unwrap();
    core.set_quality("opus128").unwrap();
    core.select_receiver(Some(" ".into())).unwrap();
    assert_eq!(
        core.engine().calls[1..],
        [
            "sender_command SetVolume(1.0)",
            "sender_command SetMuted(true)",
            "sender_command SetQuality(Opus128)",
            "sender_command SelectReceiver(None)",
        ]
    );
}

#[test]
fn bad_values_are_refused_and_change_nothing() {
    let (mut core, store, _) = core();
    assert!(core.set_quality("opus64").is_err(), "not a LAN choice");
    assert!(core.set_quality("mp3").is_err());
    assert!(core.set_sender_volume(f32::NAN).is_err());
    assert!(core.set_receiver_volume(f32::INFINITY).is_err());
    assert!(core.set_latency("fast").is_err());
    assert!(core.set_sender_muted(true).is_err(), "mute needs a running sender");
    assert!(store.saved.lock().unwrap().is_none());
    assert!(core.engine().calls.is_empty());
}

#[test]
fn a_failed_start_reports_the_error_and_leaves_the_sender_stopped() {
    let (mut core, _, _) = core();
    core.engine.fail_start = Some("capture device \"X\": no such device".into());
    let error = core.start_sending(Some("Built-in Microphone".into())).unwrap_err();
    assert!(error.contains("no such device"));
    assert!(!core.state().sender.running);
}

#[test]
fn changing_the_device_restarts_a_running_sender_only() {
    let (mut core, store, _) = core();
    core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
    assert!(core.engine().calls.is_empty());
    assert_eq!(saved(&store).sender_device.as_deref(), Some("Built-in Microphone"));
    core.start_sending(Some("Built-in Microphone".into())).unwrap();
    core.set_capture_device(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    let calls = &core.engine().calls;
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1], "stop_sender");
    assert!(calls[2].contains("iPhone (Mac Audio Bridge)"));
}

#[test]
fn sender_view_shows_status_rates_and_warnings() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    let mut snapshot = core.engine.sender.clone().unwrap();
    snapshot.status = SenderStatus {
        name: "Desk".into(),
        streaming_to: Some("Phone ABCD".into()),
        link: Some(LivenessState::Alive),
        phones: vec!["Phone".into()],
        datagrams: 1_000,
        session_bytes: 2_500_000,
        megabytes_per_hour: 36.0,
        audio_playing: true,
        ..Default::default()
    };
    snapshot.at = 10.0;
    core.engine.sender = Some(snapshot.clone());
    let view = core.state().sender;
    assert_eq!(view.packets_per_second, 100.0, "from the start (0 datagrams at 0 s)");
    snapshot.status.datagrams = 1_400;
    snapshot.at = 11.0;
    core.engine.sender = Some(snapshot.clone());
    let view = core.state().sender;
    assert_eq!(view.packets_per_second, 400.0);
    assert_eq!(view.kilobytes_per_second, 10.0);
    assert_eq!(view.session_megabytes, 2.5);
    assert_eq!(view.link.as_deref(), Some("alive"));
    assert_eq!(view.streaming_to.as_deref(), Some("Phone ABCD"));
    assert_eq!(view.phones, ["Phone"]);
    assert_eq!(view.warning, None);
    // The same count again (status not refreshed yet): the rate holds.
    snapshot.at = 11.5;
    core.engine.sender = Some(snapshot.clone());
    assert_eq!(core.state().sender.packets_per_second, 400.0);
    snapshot.other_sender = true;
    core.engine.sender = Some(snapshot.clone());
    assert!(core.state().sender.warning.unwrap().contains("Another sender"));
    snapshot.capture_failed = true;
    core.engine.sender = Some(snapshot);
    assert!(core.state().sender.warning.unwrap().contains("capture device stopped"));
}

#[test]
fn receiving_starts_with_the_chosen_mac_and_latency() {
    let (mut core, store, _) = core();
    core.set_latency("low").unwrap();
    core.set_receiver_volume(0.3).unwrap();
    let state = core.start_receiving(Some("Studio".into())).unwrap();
    assert_eq!(
        core.engine().calls,
        [format!(
            "start_receiver {:?}",
            ReceiverRequest { mac: Some("Studio".into()), latency: JitterLatencyMode::Low, volume: 0.3 }
        )]
    );
    assert!(state.receiver.running);
    assert_eq!(state.receiver.mac.as_deref(), Some("Studio"));
    assert_eq!(saved(&store).source_mac.as_deref(), Some("Studio"));
    core.set_receiver_volume(0.6).unwrap();
    assert_eq!(core.engine().calls.last().unwrap(), "set_receiver_volume 0.6");
}

#[test]
fn a_latency_change_restarts_a_running_receiver_once() {
    let (mut core, _, _) = core();
    core.start_receiving(Some("Studio".into())).unwrap();
    core.set_latency("balanced").unwrap();
    assert_eq!(core.engine().calls.len(), 1, "same latency: no restart");
    core.set_latency("safe").unwrap();
    let calls = &core.engine().calls;
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1], "stop_receiver");
    assert!(calls[2].contains("Safe"));
}

#[test]
fn switching_macs_restarts_the_receiver() {
    let (mut core, _, _) = core();
    core.start_receiving(Some("Studio".into())).unwrap();
    core.start_receiving(Some("Laptop".into())).unwrap();
    let calls = &core.engine().calls;
    assert_eq!(calls[1], "stop_receiver");
    assert!(calls[2].contains("Laptop"));
}

#[test]
fn launch_at_login_goes_through_the_login_item_and_is_saved() {
    let (mut core, store, login) = core();
    assert!(!core.state().settings.launch_at_login);
    core.set_launch_at_login(true).unwrap();
    assert_eq!(*login.enabled.lock().unwrap(), [true]);
    assert!(saved(&store).launch_at_login);
    core.set_launch_at_login(false).unwrap();
    assert_eq!(*login.enabled.lock().unwrap(), [true, false]);
}

#[test]
fn a_refused_login_item_keeps_the_setting() {
    let store = MemoryStore::default();
    let login = FakeLogin { fail: true, ..Default::default() };
    let mut core = AppCore::new(FakeEngine::default(), store.clone(), login);
    assert!(core.set_launch_at_login(true).is_err());
    assert!(!core.settings().launch_at_login);
    assert!(store.saved.lock().unwrap().is_none());
}

#[test]
fn settings_load_at_start_and_shape_the_idle_view() {
    let store = MemoryStore {
        initial: Settings { quality: "opus96".into(), sender_volume: 0.7, ..Settings::default() },
        ..Default::default()
    };
    let mut core = AppCore::new(FakeEngine::default(), store, FakeLogin::default());
    let view = core.state().sender;
    assert_eq!((view.quality.as_str(), view.volume), ("opus96", 0.7));
    assert_eq!(view.device, "Default input");
}

#[test]
fn shutdown_stops_both_sides() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    core.start_receiving(None).unwrap();
    core.shutdown();
    let state = core.state();
    assert!(!state.sender.running && !state.receiver.running);
}

#[test]
fn a_device_change_keeps_the_mute_of_a_running_sender() {
    let (mut core, _, _) = core();
    core.start_sending(Some("Built-in Microphone".into())).unwrap();
    core.engine.sender.as_mut().unwrap().status.muted = true;
    core.set_capture_device(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    let calls = &core.engine().calls;
    assert_eq!(calls[calls.len() - 1], "sender_command SetMuted(true)");
    assert!(calls[calls.len() - 2].starts_with("start_sender"));
}

#[test]
fn a_restart_of_an_unmuted_sender_sends_no_mute() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    core.start_sending(None).unwrap();
    assert!(!core.engine().calls.iter().any(|c| c.contains("SetMuted")));
}

#[test]
fn a_missing_named_device_is_refused_and_the_saved_pick_stays() {
    let store = MemoryStore {
        initial: Settings { sender_device: Some("USB Interface".into()), ..Settings::default() },
        ..Default::default()
    };
    let engine = FakeEngine { missing_device: true, ..Default::default() };
    let mut core = AppCore::new(engine, store.clone(), FakeLogin::default());
    let error = core.start_sending(Some("USB Interface".into())).unwrap_err();
    assert!(error.contains("USB Interface") && error.contains("not available"));
    assert!(core.engine().calls.is_empty(), "nothing started");
    assert!(store.saved.lock().unwrap().is_none(), "the saved pick is not overwritten");
    assert_eq!(core.settings().sender_device.as_deref(), Some("USB Interface"));
}

#[test]
fn a_missing_device_during_a_change_leaves_the_running_sender_alone() {
    let (mut core, _, _) = core();
    core.start_sending(Some("Built-in Microphone".into())).unwrap();
    assert!(core.set_capture_device(Some("Gone".into())).is_err());
    assert!(core.state().sender.running);
    assert_eq!(core.engine().calls.len(), 1, "no stop, no second start");
}

#[test]
fn polling_does_not_enumerate_devices_again() {
    let (mut core, _, _) = core();
    for _ in 0..5 {
        core.state();
    }
    core.start_sending(None).unwrap();
    core.set_sender_volume(0.5).unwrap();
    assert_eq!(core.engine().device_scans.get(), 1);
    core.refresh_devices().unwrap();
    assert_eq!(core.engine().device_scans.get(), 2);
}

#[test]
fn activity_is_a_cheap_read_of_the_running_flags() {
    let (mut core, _, _) = core();
    assert_eq!(core.activity(), (false, false));
    core.start_receiving(None).unwrap();
    assert_eq!(core.activity(), (false, true));
    core.start_sending(None).unwrap();
    let mut snapshot = core.engine.sender.clone().unwrap();
    snapshot.status.datagrams = 1_000;
    snapshot.status.streaming_to = Some("Phone ABCD".into());
    snapshot.at = 10.0;
    core.engine.sender = Some(snapshot.clone());
    let device_scans = core.engine().device_scans.get();
    let mac_scans = core.engine().mac_scans;
    for _ in 0..5 {
        assert_eq!(core.activity(), (true, true));
    }
    assert_eq!(core.engine().mac_scans, mac_scans, "no Bonjour discovery");
    assert_eq!(core.engine().device_scans.get(), device_scans, "no device scan");
    assert_eq!(core.activity(), (true, true));
    // The rate bookkeeping is untouched: the first `state()` after polling
    // still computes the rate from the start.
    assert_eq!(core.state().sender.packets_per_second, 100.0);
}

#[test]
fn activity_alone_never_scans_or_discovers() {
    let (mut core, _, _) = core();
    core.activity();
    assert_eq!(core.engine().mac_scans, 0);
    assert_eq!(core.engine().device_scans.get(), 0);
}
