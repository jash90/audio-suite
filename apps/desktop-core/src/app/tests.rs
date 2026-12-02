use std::io;
use std::sync::{Arc, Mutex};

use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::{MediaStatus, SenderStatus};
use bridge_proto::media::NowPlayingInfo;
use bridge_proto::quality::StreamPath;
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
    tailscale: TailscaleState,
    media_note: Option<String>,
    media_note_asks: std::cell::Cell<usize>,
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
    fn sender_choose_host(&mut self, address: Option<std::net::SocketAddr>) {
        self.calls.push(format!("sender_choose_host {address:?}"));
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
    fn tailscale(&mut self) -> TailscaleState {
        self.tailscale.clone()
    }
    fn media_note(&self) -> Option<String> {
        self.media_note_asks.set(self.media_note_asks.get() + 1);
        self.media_note.clone()
    }
}

/// Settings in memory; the last save is visible through the shared slot.
#[derive(Clone, Default)]
struct MemoryStore {
    saved: Arc<Mutex<Option<Settings>>>,
    initial: Settings,
    saves: Arc<std::sync::atomic::AtomicUsize>,
}

impl SettingsStore for MemoryStore {
    fn load(&self) -> Settings {
        self.saved.lock().unwrap().clone().unwrap_or_else(|| self.initial.clone())
    }
    fn save(&self, settings: &Settings) -> io::Result<()> {
        self.saves.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
                host: None,
                media_control: true,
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

// MARK: - Internet mode and media control

const MANUAL: &str = "100.64.0.10:50123";

fn manual() -> std::net::SocketAddr {
    MANUAL.parse().unwrap()
}

/// A running sender whose status says it streams.
fn streaming(core: &mut Core, status: SenderStatus) {
    let snapshot = core.engine.sender.as_mut().expect("sending");
    snapshot.status = SenderStatus { streaming_to: Some("Phone ABCD".into()), ..status };
}

#[test]
fn a_bad_manual_address_is_refused_and_changes_nothing() {
    let (mut core, store, _) = core();
    for bad in ["", "  ", "my-phone.tailnet.example", "100.64.0.10:0", "100.64.0.10:99999", "0.0.0.0"] {
        assert!(core.use_manual_address(bad).is_err(), "{bad}");
    }
    assert!(store.saved.lock().unwrap().is_none(), "nothing written");
    assert!(core.engine().calls.is_empty());
    assert!(!core.state().internet.use_manual_address);
}

#[test]
fn the_manual_address_is_saved_and_used_at_the_next_start() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Phone ABCD".into())).unwrap();
    let state = core.use_manual_address(" 100.64.0.10:50123 ").unwrap();
    assert!(core.engine().calls.is_empty(), "idle: nothing starts");
    assert_eq!(saved(&store).manual_address.as_deref(), Some(MANUAL));
    assert!(saved(&store).use_manual_address);
    assert_eq!(saved(&store).receiver.as_deref(), Some("Phone ABCD"), "the receiver pick stays for later");
    assert_eq!(state.internet.manual_address.as_deref(), Some(MANUAL));
    assert!(state.internet.use_manual_address);
    assert!(!state.internet.manual_in_use, "not streaming yet");

    core.start_sending(None).unwrap();
    let call = &core.engine().calls[0];
    assert!(call.contains(&format!("host: Some({MANUAL})")), "{call}");
    assert!(call.contains("receiver: Some(\"Phone ABCD\")"), "{call}");
}

#[test]
fn a_port_less_address_gets_the_receiver_port() {
    let (mut core, store, _) = core();
    core.use_manual_address("192.168.1.20").unwrap();
    assert_eq!(saved(&store).manual_address.as_deref(), Some("192.168.1.20:49000"));
}

#[test]
fn manual_address_and_receiver_picks_reach_a_running_sender() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Phone ABCD".into())).unwrap();
    core.start_sending(None).unwrap();
    core.use_manual_address(MANUAL).unwrap();
    core.use_receivers().unwrap();
    // Back again, then a receiver pick ends the manual address.
    core.use_manual_address(MANUAL).unwrap();
    core.select_receiver(Some("Phone WXYZ".into())).unwrap();
    // Not in use any more: going "back" twice sends nothing.
    core.use_receivers().unwrap();
    assert_eq!(
        core.engine().calls[1..],
        [
            format!("sender_choose_host Some({MANUAL})"),
            "sender_choose_host None".to_owned(),
            "sender_command SelectReceiver(Some(\"Phone ABCD\"))".to_owned(),
            format!("sender_choose_host Some({MANUAL})"),
            "sender_command SelectReceiver(Some(\"Phone WXYZ\"))".to_owned(),
        ]
    );
    let settings = saved(&store);
    assert!(!settings.use_manual_address);
    assert_eq!(settings.manual_address.as_deref(), Some(MANUAL), "the address stays saved");
}

/// The manual address sent to a sender that streams to a receiver, at
/// engine time 10 s.
fn manual_while_streaming(core: &mut Core) {
    core.start_sending(None).unwrap();
    streaming(core, SenderStatus::default());
    core.engine.sender.as_mut().unwrap().at = 10.0;
    core.use_manual_address(MANUAL).unwrap();
}

fn set_at(core: &mut Core, at: f64) {
    core.engine.sender.as_mut().unwrap().at = at;
}

#[test]
fn a_status_from_before_the_manual_pick_keeps_it() {
    let (mut core, store, _) = core();
    manual_while_streaming(&mut core);
    // The status still names the previous receiver for up to a second.
    set_at(&mut core, 11.5);
    let state = core.state();
    assert!(state.internet.use_manual_address && !state.internet.manual_in_use);
    assert!(saved(&store).use_manual_address);
    // Then the engine streams to the address.
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    set_at(&mut core, 13.0);
    let state = core.state();
    assert!(state.internet.use_manual_address && state.internet.manual_in_use);
}

#[test]
fn a_phone_connect_ends_the_manual_address() {
    let (mut core, store, _) = core();
    manual_while_streaming(&mut core);
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    set_at(&mut core, 12.0);
    assert!(core.state().internet.manual_in_use);
    // A paused sender (released by a phone) streams nowhere: still chosen.
    core.engine.sender.as_mut().unwrap().status = SenderStatus { released: true, ..Default::default() };
    assert!(core.state().internet.use_manual_address);
    // A phone's Connect: the engine dropped the host and streams to the phone.
    streaming(&mut core, SenderStatus::default());
    let state = core.state();
    assert!(!state.internet.use_manual_address && !state.internet.manual_in_use);
    let settings = saved(&store);
    assert!(!settings.use_manual_address);
    assert_eq!(settings.manual_address.as_deref(), Some(MANUAL), "the address stays saved");
    // A restart follows the engine, not the old pick.
    core.set_media_control(false).unwrap();
    let start = core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).unwrap();
    assert!(start.contains("host: None"), "{start}");
}

#[test]
fn a_restart_right_after_a_phone_connect_follows_the_engine() {
    let (mut core, _, _) = core();
    manual_while_streaming(&mut core);
    // No poll between the phone's Connect and the device change.
    streaming(&mut core, SenderStatus::default());
    set_at(&mut core, 20.0);
    core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
    let start = core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).unwrap();
    assert!(start.contains("host: None"), "{start}");
}

#[test]
fn a_stop_or_quit_right_after_a_phone_connect_saves_what_the_engine_did() {
    for quit in [false, true] {
        let (mut core, store, _) = core();
        manual_while_streaming(&mut core);
        streaming(&mut core, SenderStatus::default());
        set_at(&mut core, 20.0);
        if quit {
            core.shutdown();
        } else {
            core.stop_sending().unwrap();
        }
        assert!(!saved(&store).use_manual_address, "quit: {quit}");
    }
}

#[test]
fn a_manual_pick_before_the_start_is_kept_until_the_engine_leaves_it() {
    let (mut core, store, _) = core();
    core.use_manual_address(MANUAL).unwrap();
    core.start_sending(None).unwrap();
    // Not streaming yet (first status), then streaming to the address.
    assert!(core.state().internet.use_manual_address);
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    assert!(core.state().internet.manual_in_use);
    assert!(saved(&store).use_manual_address);
}

/// A running sender, started with `receiver` as the pick, whose status at
/// engine time `at` says a phone's Connect picked "Phone ABCD" (its
/// receiver streamed to, or `visible: false` not seen yet).
fn phone_connect(core: &mut Core, at: f64, visible: bool) {
    let snapshot = core.engine.sender.as_mut().expect("sending");
    snapshot.status = SenderStatus {
        selected_receiver: Some("Phone ABCD".into()),
        streaming_to: visible.then(|| "Phone ABCD".into()),
        ..Default::default()
    };
    snapshot.at = at;
}

fn last_start(core: &Core) -> String {
    core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).expect("a start").clone()
}

fn saves(store: &MemoryStore) -> usize {
    store.saves.load(std::sync::atomic::Ordering::Relaxed)
}

#[test]
fn a_phone_connect_becomes_the_saved_receiver_pick() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    core.start_sending(None).unwrap();
    assert!(last_start(&core).contains("receiver: Some(\"Desk Speaker\")"));
    phone_connect(&mut core, 10.0, true);
    let state = core.state();
    assert_eq!(state.sender.selected_receiver.as_deref(), Some("Phone ABCD"));
    assert_eq!(state.settings.receiver.as_deref(), Some("Phone ABCD"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Phone ABCD"));
    // Polls that change nothing do not write.
    let writes = saves(&store);
    core.state();
    core.state();
    assert_eq!(saves(&store), writes);
    // A restart (media toggle) streams to the phone, not the old pick.
    core.set_media_control(false).unwrap();
    assert!(last_start(&core).contains("receiver: Some(\"Phone ABCD\")"), "{}", last_start(&core));
    // So does the next launch.
    let mut relaunched = AppCore::new(FakeEngine::default(), store.clone(), FakeLogin::default());
    relaunched.start_sending(None).unwrap();
    assert!(last_start(&relaunched).contains("receiver: Some(\"Phone ABCD\")"));
}

#[test]
fn a_restart_stop_or_quit_right_after_a_phone_connect_keeps_its_receiver() {
    for end in ["device", "stop", "quit"] {
        let (mut core, store, _) = core();
        core.select_receiver(Some("Desk Speaker".into())).unwrap();
        core.start_sending(None).unwrap();
        // No poll between the phone's Connect and the command.
        phone_connect(&mut core, 10.0, true);
        match end {
            "device" => {
                core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
                assert!(last_start(&core).contains("receiver: Some(\"Phone ABCD\")"), "{}", last_start(&core));
            }
            "stop" => {
                core.stop_sending().unwrap();
            }
            _ => core.shutdown(),
        }
        assert_eq!(saved(&store).receiver.as_deref(), Some("Phone ABCD"), "{end}");
    }
}

#[test]
fn a_phone_connect_before_its_receiver_is_seen_ends_the_manual_address() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    manual_while_streaming(&mut core);
    // Nothing streams yet (the phone's receiver is not visible), but the
    // engine dropped the host for the phone's receiver.
    phone_connect(&mut core, 20.0, false);
    let state = core.state();
    assert!(!state.internet.use_manual_address);
    assert_eq!(state.sender.selected_receiver.as_deref(), Some("Phone ABCD"));
    let settings = saved(&store);
    assert!(!settings.use_manual_address);
    assert_eq!(settings.receiver.as_deref(), Some("Phone ABCD"));
    assert_eq!(settings.manual_address.as_deref(), Some(MANUAL), "the address stays saved");
    core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
    let start = last_start(&core);
    assert!(start.contains("host: None") && start.contains("receiver: Some(\"Phone ABCD\")"), "{start}");
}

#[test]
fn a_status_from_before_the_users_own_receiver_pick_keeps_it() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    phone_connect(&mut core, 10.0, true);
    core.state();
    // The user picks another receiver; the status names the phone's for
    // up to a second more.
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    set_at(&mut core, 11.5);
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    // Automatic as well.
    core.select_receiver(None).unwrap();
    set_at(&mut core, 13.0);
    assert_eq!(core.state().sender.selected_receiver, None);
    // Then the engine reports automatic: nothing to follow.
    core.engine.sender.as_mut().unwrap().status.selected_receiver = None;
    set_at(&mut core, 20.0);
    assert_eq!(core.state().sender.selected_receiver, None);
    assert_eq!(saved(&store).receiver, None);
    // A later phone Connect is followed again.
    phone_connect(&mut core, 30.0, true);
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Phone ABCD"));
}

#[test]
fn no_pick_in_the_engine_keeps_the_saved_one() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    core.start_sending(None).unwrap();
    // No status yet, then streaming to the address (the engine's pick is
    // cleared by the chosen host): the receiver pick stays for later.
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    set_at(&mut core, 10.0);
    core.use_manual_address(MANUAL).unwrap();
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    set_at(&mut core, 20.0);
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    core.use_receivers().unwrap();
    assert_eq!(
        core.engine().calls.last().map(String::as_str),
        Some("sender_command SelectReceiver(Some(\"Desk Speaker\"))")
    );
}

#[test]
fn back_to_automatic_sends_no_receiver_pick() {
    let (mut core, _, _) = core();
    core.use_manual_address(MANUAL).unwrap();
    core.start_sending(None).unwrap();
    core.use_receivers().unwrap();
    assert_eq!(core.engine().calls[1..], ["sender_choose_host None"]);
}

#[test]
fn the_internet_view_shows_tailscale_and_the_path() {
    let (mut core, _, _) = core();
    core.engine.tailscale = TailscaleState::NotInstalled;
    let idle = core.state().internet;
    assert_eq!(idle.tailscale, "notInstalled");
    assert_eq!((idle.path, idle.path_label, idle.manual_in_use), (None, None, false));
    core.engine.tailscale = TailscaleState::Running;
    assert_eq!(core.state().internet.tailscale, "on");

    core.start_sending(None).unwrap();
    // A running sender's own answer wins; its "not polled yet" does not.
    assert_eq!(core.state().internet.tailscale, "on", "sender Unknown: the window's monitor");
    core.engine.sender.as_mut().unwrap().status.tailscale = TailscaleState::NotRunning("Stopped".into());
    assert_eq!(core.state().internet.tailscale, "notRunning");
    // Waiting (no target): no path even if the status kept one.
    core.engine.sender.as_mut().unwrap().status.path = Some(StreamPath::Local);
    assert_eq!(core.state().internet.path, None);
    streaming(&mut core, SenderStatus { path: Some(StreamPath::Local), ..Default::default() });
    let lan = core.state().internet;
    assert_eq!((lan.path.as_deref(), lan.path_label.as_deref()), (Some("lan"), Some("Wi-Fi (LAN)")));
    streaming(&mut core, SenderStatus { path: Some(StreamPath::TailscaleRelay), ..Default::default() });
    assert_eq!(core.state().internet.path.as_deref(), Some("tailnet"));
    streaming(&mut core, SenderStatus { path: Some(StreamPath::TailscaleDirect), host_target: true, ..Default::default() });
    let manual = core.state().internet;
    assert!(manual.manual_in_use);
    assert_eq!(manual.path.as_deref(), Some("tailnet"));
    assert_eq!(manual.path_label.as_deref(), Some("Manual address, Tailscale, direct"));
}

#[test]
fn media_control_is_on_by_default_and_reaches_the_start() {
    let (mut core, _, _) = core();
    core.engine.media_note = Some("Now Playing needs mediaremote-adapter".into());
    let idle = core.state().media;
    assert!(idle.enabled);
    assert_eq!(idle.forwarding, None, "not sending");
    assert_eq!(idle.note.as_deref(), Some("Now Playing needs mediaremote-adapter"));
    for _ in 0..3 {
        core.state();
    }
    assert_eq!(core.engine().media_note_asks.get(), 1, "polls do not ask again");
    // The adapter is installed while the app runs: the next window open
    // asks again.
    core.engine.media_note = None;
    assert_eq!(core.state().media.note.as_deref(), Some("Now Playing needs mediaremote-adapter"), "a poll keeps it");
    let reopened = core.refresh_devices().unwrap().media;
    assert_eq!(core.engine().media_note_asks.get(), 2);
    assert_eq!(reopened.note, None);
    core.start_sending(None).unwrap();
    assert!(core.engine().calls[0].contains("media_control: true"));
}

#[test]
fn a_sender_without_its_media_system_says_why() {
    let (mut core, _, _) = core();
    core.engine.media_note = Some("Now Playing needs mediaremote-adapter".into());
    core.start_sending(None).unwrap();
    // No reason from the engine: the note, then the generic line.
    assert_eq!(core.state().media.note.as_deref(), Some("Now Playing needs mediaremote-adapter"));
    core.engine.media_note = None;
    core.refresh_devices().unwrap();
    assert_eq!(core.state().media.note.as_deref(), Some("Media control is not available."));
    // The engine's own reason wins.
    core.engine.sender.as_mut().unwrap().media_error = Some("MediaRemote is missing.".into());
    let view = core.state().media;
    assert_eq!((view.forwarding, view.note.as_deref()), (Some(false), Some("MediaRemote is missing.")));
}

#[test]
fn turning_media_control_off_restarts_only_a_running_sender_and_keeps_the_mute() {
    let (mut core, store, _) = core();
    core.set_media_control(false).unwrap();
    assert!(core.engine().calls.is_empty(), "idle: saved only");
    assert!(!saved(&store).media_control);
    let off = core.state().media;
    assert!(!off.enabled);
    assert!(off.note.unwrap().contains("mutes"));
    core.start_sending(None).unwrap();
    assert!(core.engine().calls[0].contains("media_control: false"));
    core.set_media_control(false).unwrap();
    assert_eq!(core.engine().calls.len(), 1, "no change: no restart");

    core.engine.sender.as_mut().unwrap().status.muted = true;
    core.set_media_control(true).unwrap();
    let calls = &core.engine().calls;
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[1], "stop_sender");
    assert!(calls[2].starts_with("start_sender") && calls[2].contains("media_control: true"));
    assert_eq!(calls[3], "sender_command SetMuted(true)");
}

#[test]
fn now_playing_and_its_artwork_come_from_the_running_sender() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    let info = NowPlayingInfo {
        album: None,
        app: Some("Player".into()),
        artist: Some("Artist".into()),
        artwork: Some(vec![0xFF, 0xD8, 0xFF, 0xE0]),
        can_control: true,
        duration: Some(180.0),
        elapsed: Some(1.0),
        is_playing: true,
        title: "Track".into(),
    };
    let media = MediaStatus { can_control: true, problem: None, now_playing: Some(info.clone()) };
    core.engine.sender.as_mut().unwrap().status.media = Some(media.clone());
    let view = core.state().media;
    assert_eq!(view.forwarding, Some(true));
    assert_eq!(view.note, None);
    let playing = view.now_playing.expect("something plays");
    assert_eq!((playing.title.as_str(), playing.artist.as_deref(), playing.app.as_deref()), ("Track", Some("Artist"), Some("Player")));
    assert!(playing.playing);
    let key = playing.artwork_key.expect("artwork");
    assert_eq!(core.artwork(&key).as_deref(), Some("data:image/jpeg;base64,/9j/4A=="));
    assert_eq!(core.artwork("stale"), None);
    let json = serde_json::to_string(&core.state()).unwrap();
    assert!(!json.contains("/9j/4A"), "the picture stays out of the polled state");

    // New artwork: a new key, the old one is gone.
    let mut other = info.clone();
    other.artwork = Some(vec![1, 2, 3]);
    core.engine.sender.as_mut().unwrap().status.media =
        Some(MediaStatus { now_playing: Some(other), ..media.clone() });
    let new_key = core.state().media.now_playing.unwrap().artwork_key.unwrap();
    assert_ne!(new_key, key);
    assert_eq!(core.artwork(&key), None);
    assert!(core.artwork(&new_key).is_some());

    // The player cannot be controlled, or Now Playing cannot be read.
    core.engine.sender.as_mut().unwrap().status.media =
        Some(MediaStatus { can_control: false, problem: Some("adapter missing".into()), now_playing: None });
    let view = core.state().media;
    assert_eq!(view.forwarding, Some(false));
    assert_eq!(view.note.as_deref(), Some("adapter missing"));
    assert_eq!(view.now_playing, None);
    assert_eq!(core.artwork(&new_key), None, "no picture without Now Playing");

    // Asked for but the engine has no media system.
    core.engine.sender.as_mut().unwrap().status.media = None;
    let view = core.state().media;
    assert_eq!(view.forwarding, Some(false));
    assert!(view.note.is_some());
}

#[test]
fn internet_and_media_settings_load_at_start() {
    let store = MemoryStore {
        initial: Settings {
            manual_address: Some(MANUAL.into()),
            use_manual_address: true,
            media_control: false,
            ..Settings::default()
        },
        ..Default::default()
    };
    let mut core = AppCore::new(FakeEngine::default(), store, FakeLogin::default());
    let state = core.state();
    assert!(state.internet.use_manual_address && !state.media.enabled);
    core.start_sending(None).unwrap();
    let call = &core.engine().calls[0];
    assert!(call.contains(&format!("host: Some({})", manual())) && call.contains("media_control: false"), "{call}");
}
