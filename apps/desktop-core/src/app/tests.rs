use std::io;
use std::sync::{Arc, Mutex};

use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::{MediaStatus, SenderSelection, SenderStatus};
use bridge_proto::media::{MediaCommand, NowPlayingInfo};
use bridge_proto::quality::StreamPath;
use bridge_proto::selection::LivenessState;

use super::*;
use crate::engine::{BridgeOutput, OutputAction, ReceiverSnapshot, SenderSnapshot};
use crate::model::{CaptureDevice, DeviceKind, MacEntry, SoundDevice};

/// A change of the receiver choice, as the engine's control loop takes it.
#[derive(Clone, Debug)]
enum SelectionChange {
    /// A pick from this app (`SelectReceiver`), with its ticket.
    Pick(Option<String>, u64),
    /// A host from this app (`choose_host`), with its ticket.
    Host(Option<std::net::SocketAddr>, u64),
    /// A phone's Connect, with the receiver its hello named.
    PhoneConnect(String),
}

/// The engine's receiver choice the way `SenderService` handles it: this
/// app's picks and the phones' Connects queue up until the control loop
/// runs ([`FakeEngine::engine_runs`]), which applies them in order and
/// publishes the result; a stop applies what is queued first. The
/// once-a-second status ([`SenderSnapshot::status`]) is separate and set
/// by each test, so it can lag behind.
#[derive(Debug, Default)]
struct FakeSelection {
    receiver: Option<String>,
    host: Option<String>,
    generation: u64,
    picks_sent: u64,
    applied: u64,
    queue: Vec<SelectionChange>,
}

impl FakeSelection {
    fn started(request: &SenderRequest) -> Self {
        // A host given at start clears the stored pick (`choose_host`).
        let host = request.host.map(|a| a.ip().to_string());
        let receiver = if host.is_some() { None } else { request.receiver.clone() };
        Self { receiver, host, ..Self::default() }
    }

    fn send(&mut self, choice: impl FnOnce(u64) -> SelectionChange) {
        self.picks_sent += 1;
        self.queue.push(choice(self.picks_sent));
    }

    /// The control loop: applies the queue, as `SenderController` does
    /// (an empty name is automatic, a host clears the pick, a pick or a
    /// Connect clears the host).
    fn run(&mut self) {
        for choice in std::mem::take(&mut self.queue) {
            let (receiver, host) = match choice {
                SelectionChange::Pick(name, ticket) => {
                    self.applied = ticket;
                    (name, None)
                }
                SelectionChange::Host(Some(address), ticket) => {
                    self.applied = ticket;
                    (None, Some(address.ip().to_string()))
                }
                SelectionChange::Host(None, ticket) => {
                    self.applied = ticket;
                    (self.receiver.clone(), None)
                }
                SelectionChange::PhoneConnect(name) => (Some(name), None),
            };
            let receiver = receiver.filter(|n| !n.is_empty());
            if (&receiver, &host) != (&self.receiver, &self.host) {
                (self.receiver, self.host) = (receiver, host);
                self.generation += 1;
            }
        }
    }

    fn published(&self) -> SenderSelection {
        SenderSelection {
            receiver: self.receiver.clone(),
            host: self.host.clone(),
            generation: self.generation,
            pending: self.applied < self.picks_sent,
        }
    }
}

/// Records every call; holds the sender / receiver "running" state.
#[derive(Default)]
struct FakeEngine {
    calls: Vec<String>,
    sender: Option<SenderSnapshot>,
    selection: FakeSelection,
    receiver: Option<ReceiverSnapshot>,
    fail_start: Option<String>,
    device_scans: std::cell::Cell<usize>,
    mac_scans: usize,
    missing_device: bool,
    tailscale: TailscaleState,
    media_note: Option<String>,
    media_note_asks: std::cell::Cell<usize>,
    /// The Now Playing picture behind the status' `artwork_key`.
    picture: Option<Vec<u8>>,
    /// Full sender snapshots built (what the tray's poll must not do).
    sender_snapshots: usize,
    receiver_snapshots: usize,
    artwork_fetches: usize,
    /// A phone's Connect the next started engine applies before anything
    /// polls it.
    connect_on_start: Option<String>,
    /// The parsed `tailscale status` the peer picker reads.
    tailscale_status: Option<bridge_proto::tailscale::TailscaleStatus>,
    /// Bluetooth idle listener: timeouts it was started with, stops, whether
    /// it supports the platform, and a start that fails.
    bt_starts: Vec<f64>,
    bt_stops: usize,
    bt_supported: bool,
    bt_fail: Option<String>,
    bt_report: crate::bt_idle::BtIdleReport,
    /// The bridge output (`None`: not macOS).
    bridge: Option<BridgeOutput>,
    bridge_lookups: usize,
    /// The automatic-mode output buttons pressed.
    output_actions: Vec<OutputAction>,
    /// What the phone mic's meter reads.
    mic_level: f32,
    /// An app plays to the bridge output.
    bridge_playing: Option<bool>,
    /// The Mac's output and input (`None`: not macOS).
    sound: Option<SystemSoundView>,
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
        let mut status = SenderStatus { name: "Desk".into(), quality: request.quality, volume: request.volume, ..Default::default() };
        if request.follow_output {
            status.output = Some(bridge_engine::sender_output::OutputState {
                follow_default: true,
                driver_installed: true,
                default_output_name: Some("MacBook Pro Speakers".into()),
                remembered: request.remembered_output.clone(),
                ..Default::default()
            });
        }
        self.sender = Some(SenderSnapshot {
            status,
            device_label: request.device.clone().unwrap_or_else(|| "Default".into()),
            ..Default::default()
        });
        self.selection = FakeSelection::started(&request);
        if let Some(receiver) = self.connect_on_start.take() {
            self.selection.queue.push(SelectionChange::PhoneConnect(receiver));
            self.selection.run();
        }
        Ok(())
    }
    fn stop_sender(&mut self) -> Option<SenderSelection> {
        self.calls.push("stop_sender".into());
        // What arrived before the stop still counts.
        self.selection.run();
        self.sender.take().map(|_| self.selection.published())
    }
    fn sender_command(&mut self, command: LocalCommand) {
        self.calls.push(format!("sender_command {command:?}"));
        if let LocalCommand::SelectReceiver(name) = command {
            self.selection.send(|ticket| SelectionChange::Pick(name, ticket));
        }
    }
    fn sender_media(&mut self, command: MediaCommand) {
        self.calls.push(format!("sender_media {command:?}"));
    }
    fn sender_choose_host(&mut self, address: Option<std::net::SocketAddr>) {
        self.calls.push(format!("sender_choose_host {address:?}"));
        self.selection.send(|ticket| SelectionChange::Host(address, ticket));
    }
    fn sender_snapshot(&mut self) -> Option<SenderSnapshot> {
        self.sender_snapshots += 1;
        let mut snapshot = self.sender.clone()?;
        snapshot.selection = self.selection.published();
        Some(snapshot)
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
        self.receiver_snapshots += 1;
        self.receiver.clone()
    }
    fn sender_running(&mut self) -> bool {
        self.sender.is_some()
    }
    fn receiver_running(&mut self) -> bool {
        self.receiver.is_some()
    }
    fn sender_artwork(&mut self) -> Option<Arc<Vec<u8>>> {
        self.artwork_fetches += 1;
        self.picture.clone().map(Arc::new)
    }
    fn sender_mic_level(&mut self) -> f32 {
        if self.sender.is_some() { self.mic_level } else { 0.0 }
    }
    fn tailscale(&mut self) -> TailscaleState {
        self.tailscale.clone()
    }
    fn bridge_output_playing(&mut self) -> Option<bool> {
        self.bridge_playing
    }
    fn tailscale_status(&mut self) -> Option<bridge_proto::tailscale::TailscaleStatus> {
        self.tailscale_status.clone()
    }
    fn system_sound(&self) -> Option<SystemSoundView> {
        self.sound.clone()
    }
    fn set_system_device(&mut self, input: bool, uid: &str) -> Result<(), String> {
        self.calls.push(format!("set_system_device input={input} {uid}"));
        let sound = self.sound.as_mut().ok_or("not macOS")?;
        if !sound.devices(input).iter().any(|d| d.uid == uid) {
            return Err("That device is not connected any more.".into());
        }
        *(if input { &mut sound.input } else { &mut sound.output }) = Some(uid.into());
        Ok(())
    }
    fn set_system_volume(&mut self, volume: f32) -> Result<(), String> {
        self.calls.push(format!("set_system_volume {volume}"));
        let sound = self.sound.as_mut().ok_or("not macOS")?;
        if sound.output_volume.is_none() {
            return Err("no volume control".into());
        }
        sound.output_volume = Some(volume);
        Ok(())
    }
    fn bt_idle_supported(&self) -> bool {
        self.bt_supported
    }
    fn bt_idle_start(&mut self, minutes: f64) -> Result<(), String> {
        if let Some(why) = &self.bt_fail {
            return Err(why.clone());
        }
        self.bt_starts.push(minutes);
        Ok(())
    }
    fn bt_idle_stop(&mut self) {
        self.bt_stops += 1;
    }
    fn bt_idle_report(&mut self) -> crate::bt_idle::BtIdleReport {
        self.bt_report.clone()
    }
    fn media_note(&self) -> Option<String> {
        self.media_note_asks.set(self.media_note_asks.get() + 1);
        self.media_note.clone()
    }
    fn bridge_output(&mut self) -> BridgeOutput {
        self.bridge_lookups += 1;
        self.bridge.unwrap_or(BridgeOutput::Unsupported)
    }
    fn sender_output_action(&mut self, action: OutputAction) {
        self.calls.push(format!("sender_output_action {action:?}"));
        self.output_actions.push(action);
    }
    fn sender_streaming(&mut self) -> bool {
        self.sender.as_ref().is_some_and(|s| s.status.streaming_to.is_some())
    }
}

/// Settings in memory; the last save is visible through the shared slot.
#[derive(Clone, Default)]
struct MemoryStore {
    saved: Arc<Mutex<Option<Settings>>>,
    initial: Settings,
    saves: Arc<std::sync::atomic::AtomicUsize>,
    /// Every write fails while set (a full disk, a read-only file).
    failing: Arc<std::sync::atomic::AtomicBool>,
}

impl SettingsStore for MemoryStore {
    fn load(&self) -> Settings {
        self.saved.lock().unwrap().clone().unwrap_or_else(|| self.initial.clone())
    }
    fn save(&self, settings: &Settings) -> io::Result<()> {
        if self.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::other("disk full"));
        }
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
                stats_log: false,
                follow_output: false,
                remembered_output: None,
                internet_quality: Default::default(),
                tailnet_book: Default::default(),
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

/// A login item that reports what the system has, as `SystemLoginItem`.
#[derive(Clone, Default)]
struct ReportingLogin {
    on: Arc<Mutex<bool>>,
    fail: bool,
}

impl LoginItem for ReportingLogin {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        if self.fail {
            return Err("needs approval".into());
        }
        *self.on.lock().unwrap() = enabled;
        Ok(())
    }
    fn is_enabled(&self) -> Option<bool> {
        Some(*self.on.lock().unwrap())
    }
}

#[test]
fn the_switch_shows_the_login_item_not_the_shared_setting() {
    // The Tauri app turned it on in the shared file; this app's own login
    // item was never registered.
    let store = MemoryStore { initial: Settings { launch_at_login: true, ..Settings::default() }, ..Default::default() };
    let login = ReportingLogin::default();
    let mut core = AppCore::new(FakeEngine::default(), store.clone(), login.clone());
    assert!(!core.state().settings.launch_at_login, "not registered: off");
    assert!(core.settings().launch_at_login, "the shared setting itself is left alone");
    assert_eq!(store.saves.load(std::sync::atomic::Ordering::Relaxed), 0);
    core.set_launch_at_login(true).unwrap();
    assert!(core.state().settings.launch_at_login);
    // Removed meanwhile (System Settings, another build): off at the next start.
    *login.on.lock().unwrap() = false;
    let mut core = AppCore::new(FakeEngine::default(), store.clone(), login.clone());
    assert!(!core.state().settings.launch_at_login);
    // A refusal (approval needed) shows what the item reports, still off.
    let refusing = ReportingLogin { fail: true, ..Default::default() };
    let mut core = AppCore::new(FakeEngine::default(), store, refusing);
    assert!(core.set_launch_at_login(true).is_err());
    assert!(!core.state().settings.launch_at_login);
}

/// A login item waiting for approval, as `SystemLoginItem` reports it.
#[derive(Clone, Default)]
struct PendingLogin {
    pending: Arc<Mutex<bool>>,
    opened: Arc<Mutex<usize>>,
}

impl LoginItem for PendingLogin {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        *self.pending.lock().unwrap() = enabled;
        // As `SystemLoginItem`: registered, but waiting for the allowance.
        if enabled { Err(crate::login_item::NEEDS_APPROVAL.into()) } else { Ok(()) }
    }
    fn is_enabled(&self) -> Option<bool> {
        Some(*self.pending.lock().unwrap())
    }
    fn needs_approval(&self) -> bool {
        *self.pending.lock().unwrap()
    }
    fn open_settings(&self) -> Result<(), String> {
        *self.opened.lock().unwrap() += 1;
        Ok(())
    }
}

#[test]
fn a_login_item_waiting_for_approval_shows_until_it_is_allowed() {
    let login = PendingLogin::default();
    let mut pending = AppCore::new(FakeEngine::default(), MemoryStore::default(), login.clone());
    assert!(!pending.state().login_needs_approval);
    // Waiting for the allowance is not an error: the banner says it, and
    // the shared setting is saved as on.
    let state = pending.set_launch_at_login(true).unwrap();
    assert!(state.settings.launch_at_login && state.login_needs_approval, "registered, waiting");
    assert!(pending.settings().launch_at_login);
    pending.open_login_items().unwrap();
    assert_eq!(*login.opened.lock().unwrap(), 1);
    // Allowed in System Settings: the next state (the window's poll, also
    // right after it opens) shows it, with no restart or refresh.
    *login.pending.lock().unwrap() = false;
    let state = pending.state();
    assert!(!state.login_needs_approval && !state.settings.launch_at_login, "read again: the item is gone");
    *login.pending.lock().unwrap() = true;
    assert!(pending.state().login_needs_approval, "and waiting again");
    // A login item that cannot open the pane says so.
    let (mut plain, _, _) = core();
    assert!(plain.open_login_items().is_err());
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
    assert_eq!(view.device, "iPhone (Mac Audio Bridge)");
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
    let (sender_snapshots, receiver_snapshots) = (core.engine().sender_snapshots, core.engine().receiver_snapshots);
    for _ in 0..5 {
        assert_eq!(core.activity(), (true, true));
    }
    assert_eq!(core.engine().sender_snapshots, sender_snapshots, "activity builds no sender snapshot");
    assert_eq!(core.engine().receiver_snapshots, receiver_snapshots, "activity builds no receiver snapshot");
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

/// The engine's control loop runs: the picks and Connects queued so far
/// are applied and published.
fn engine_runs(core: &mut Core) {
    core.engine.selection.run();
}

/// A phone's Connect reaches the engine (applied at its next run, or by
/// the stop).
fn phone_connects(core: &mut Core, receiver: &str) {
    core.engine.selection.queue.push(SelectionChange::PhoneConnect(receiver.into()));
}

/// The manual address sent to a sender that streams to a receiver, at
/// engine time 10 s (not applied yet).
fn manual_while_streaming(core: &mut Core) {
    core.start_sending(None).unwrap();
    streaming(core, SenderStatus::default());
    set_at(core, 10.0);
    core.use_manual_address(MANUAL).unwrap();
}

fn set_at(core: &mut Core, at: f64) {
    core.engine.sender.as_mut().unwrap().at = at;
}

fn last_start(core: &Core) -> String {
    core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).expect("a start").clone()
}

fn saves(store: &MemoryStore) -> usize {
    store.saves.load(std::sync::atomic::Ordering::Relaxed)
}

#[test]
fn a_selection_from_before_the_manual_pick_keeps_it() {
    let (mut core, store, _) = core();
    manual_while_streaming(&mut core);
    // The engine has not taken the address yet: its selection and status
    // still name the previous target.
    set_at(&mut core, 11.5);
    let state = core.state();
    assert!(state.internet.use_manual_address && !state.internet.manual_in_use);
    assert!(saved(&store).use_manual_address);
    // Then it streams to the address.
    engine_runs(&mut core);
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    set_at(&mut core, 13.0);
    let state = core.state();
    assert!(state.internet.use_manual_address && state.internet.manual_in_use);
}

#[test]
fn a_phone_connect_ends_the_manual_address() {
    let (mut core, store, _) = core();
    manual_while_streaming(&mut core);
    engine_runs(&mut core);
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    assert!(core.state().internet.manual_in_use);
    // A paused sender (released by a phone) streams nowhere: still chosen.
    core.engine.sender.as_mut().unwrap().status = SenderStatus { released: true, ..Default::default() };
    assert!(core.state().internet.use_manual_address);
    // A phone's Connect: the engine dropped the host for the phone's
    // receiver (the status still says the host).
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    let state = core.state();
    assert!(!state.internet.use_manual_address);
    let settings = saved(&store);
    assert!(!settings.use_manual_address);
    assert_eq!(settings.receiver.as_deref(), Some("Phone ABCD"));
    assert_eq!(settings.manual_address.as_deref(), Some(MANUAL), "the address stays saved");
    // A restart follows the engine, not the old pick.
    core.set_media_control(false).unwrap();
    let start = last_start(&core);
    assert!(start.contains("host: None") && start.contains("receiver: Some(\"Phone ABCD\")"), "{start}");
}

/// Finding: a phone's Connect less than a second before a restart, Stop
/// or Quit was lost (the status had not caught up), and the next start
/// went back to the old target. The engine's final selection has it.
#[test]
fn a_restart_stop_or_quit_right_after_a_phone_connect_follows_the_engine() {
    for end in ["device", "media", "stop", "quit"] {
        for manual in [false, true] {
            let (mut core, store, _) = core();
            core.select_receiver(Some("Desk Speaker".into())).unwrap();
            if manual {
                core.use_manual_address(MANUAL).unwrap();
            }
            core.start_sending(None).unwrap();
            core.state();
            // Not even processed by the engine yet, and no poll since.
            phone_connects(&mut core, "Phone ABCD");
            let writes = saves(&store);
            match end {
                "device" => core.set_capture_device(Some("Built-in Microphone".into())).map(drop).unwrap(),
                "media" => core.set_media_control(false).map(drop).unwrap(),
                "stop" => core.stop_sending().map(drop).unwrap(),
                _ => {
                    core.shutdown();
                    // Quit, then the app's exit event: stopped already.
                    core.shutdown();
                }
            }
            // The final selection is written once (a restart writes it with
            // the device or the media toggle).
            assert_eq!(saves(&store) - writes, 1, "{end}, manual: {manual}");
            let settings = saved(&store);
            assert_eq!(settings.receiver.as_deref(), Some("Phone ABCD"), "{end}, manual: {manual}");
            assert!(!settings.use_manual_address, "{end}, manual: {manual}");
            if matches!(end, "device" | "media") {
                let start = last_start(&core);
                assert!(start.contains("host: None") && start.contains("receiver: Some(\"Phone ABCD\")"), "{start}");
            }
        }
    }
}

/// Each engine counts its generations from 0: a Connect the restarted
/// engine applies before its first poll is followed, although its
/// generation equals the one last seen from the engine before the restart.
#[test]
fn a_restarted_engine_s_generations_count_afresh() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Phone ABCD"));
    core.engine.connect_on_start = Some("Phone WXYZ".into());
    let state = core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
    assert_eq!(core.engine.selection.generation, 1, "the same generation as before the restart");
    assert_eq!(state.sender.selected_receiver.as_deref(), Some("Phone WXYZ"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Phone WXYZ"));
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

#[test]
fn a_phone_connect_becomes_the_saved_receiver_pick() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    core.start_sending(None).unwrap();
    assert!(last_start(&core).contains("receiver: Some(\"Desk Speaker\")"));
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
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
fn a_phone_connect_before_its_receiver_is_seen_ends_the_manual_address() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    manual_while_streaming(&mut core);
    engine_runs(&mut core);
    // Nothing streams yet (the phone's receiver is not visible), but the
    // engine dropped the host for the phone's receiver.
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    core.engine.sender.as_mut().unwrap().status = SenderStatus::default();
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
fn a_selection_from_before_the_users_own_receiver_pick_keeps_it() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    core.state();
    // The user picks another receiver; the engine has not taken it yet
    // and still names the phone's.
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    // Automatic as well.
    core.select_receiver(None).unwrap();
    assert_eq!(core.state().sender.selected_receiver, None);
    // Then the engine reports automatic: nothing to follow.
    engine_runs(&mut core);
    assert_eq!(core.state().sender.selected_receiver, None);
    assert_eq!(saved(&store).receiver, None);
    // A later phone Connect is followed again.
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Phone ABCD"));
}

/// Finding: a phone's Connect within 2 s of the user's own pick, then a
/// stop inside that window, dropped the engine's newer choice (a time
/// window cannot tell "the engine changed its choice after my pick" from
/// "the status has not caught up"). Whatever order the engine took them
/// in is what is saved.
#[test]
fn a_phone_connect_right_after_the_users_own_pick_is_followed_in_the_engines_order() {
    for (phone_last, poll) in [(true, false), (true, true), (false, false), (false, true)] {
        let (mut core, store, _) = core();
        core.start_sending(None).unwrap();
        if phone_last {
            core.select_receiver(Some("Desk Speaker".into())).unwrap();
            engine_runs(&mut core);
            phone_connects(&mut core, "Phone ABCD");
        } else {
            phone_connects(&mut core, "Phone ABCD");
            core.select_receiver(Some("Desk Speaker".into())).unwrap();
        }
        engine_runs(&mut core);
        if poll {
            core.state();
        }
        core.stop_sending().unwrap();
        let expected = if phone_last { "Phone ABCD" } else { "Desk Speaker" };
        assert_eq!(saved(&store).receiver.as_deref(), Some(expected), "phone last: {phone_last}, poll: {poll}");
        // And the manual address the same way.
        let (mut core, store, _) = self::core();
        core.start_sending(None).unwrap();
        core.use_manual_address(MANUAL).unwrap();
        if phone_last {
            engine_runs(&mut core);
        }
        phone_connects(&mut core, "Phone ABCD");
        if !phone_last {
            // Reorder: the Connect reached the engine before the address.
            let queue = &mut core.engine.selection.queue;
            queue.rotate_right(1);
        }
        engine_runs(&mut core);
        if poll {
            core.state();
        }
        core.shutdown();
        assert_eq!(saved(&store).use_manual_address, !phone_last, "manual, phone last: {phone_last}, poll: {poll}");
    }
}

/// Finding: a control loop that stalls for seconds (two phones that
/// stopped reading, a 1 s write timeout each) let a time window expire,
/// and the stale status overwrote the user's pick. A pending pick wins
/// however long the engine takes.
#[test]
fn a_stalled_engine_never_turns_a_stale_selection_into_a_save() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    // A phone's Connect the window has not polled yet, then the user's
    // pick; the engine stalls before taking it.
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    for at in [1.0, 3.0, 6.0, 30.0] {
        set_at(&mut core, at);
        let state = core.state();
        assert_eq!(state.sender.selected_receiver.as_deref(), Some("Desk Speaker"), "{at}");
    }
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    // The same for a stop during the stall: the stop applies the pick.
    core.stop_sending().unwrap();
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    // And the manual address.
    let (mut core, store, _) = self::core();
    core.start_sending(None).unwrap();
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    core.use_manual_address(MANUAL).unwrap();
    for at in [3.0, 30.0] {
        set_at(&mut core, at);
        assert!(core.state().internet.use_manual_address, "{at}");
    }
    assert!(saved(&store).use_manual_address);
}

/// A phone whose hello named no receiver: its Connect makes the engine
/// automatic (and drops the host, as Swift). The settings follow, and the
/// empty name is never saved as a pick.
#[test]
fn a_connect_without_a_receiver_name_is_saved_as_automatic_never_as_an_empty_pick() {
    for manual in [false, true] {
        let (mut core, store, _) = core();
        core.select_receiver(Some("Desk Speaker".into())).unwrap();
        if manual {
            core.use_manual_address(MANUAL).unwrap();
        }
        core.start_sending(None).unwrap();
        phone_connects(&mut core, "");
        engine_runs(&mut core);
        let state = core.state();
        assert_eq!(state.sender.selected_receiver, None, "manual: {manual}");
        assert!(!state.internet.use_manual_address, "manual: {manual}");
        let settings = saved(&store);
        assert_eq!(settings.receiver, None, "manual: {manual}");
        assert!(!settings.use_manual_address);
        // Restarted the same way.
        core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
        let start = last_start(&core);
        assert!(start.contains("receiver: None") && start.contains("host: None"), "{start}");
        // Right before a stop, too.
        phone_connects(&mut core, "Phone ABCD");
        engine_runs(&mut core);
        phone_connects(&mut core, " ");
        core.stop_sending().unwrap();
        assert_eq!(saved(&store).receiver, None, "a blank name is no pick either");
    }
}

#[test]
fn no_pick_in_the_engine_keeps_the_saved_one() {
    let (mut core, store, _) = core();
    core.select_receiver(Some("Desk Speaker".into())).unwrap();
    core.start_sending(None).unwrap();
    // No status yet, then streaming to the address (the engine's pick is
    // cleared by the chosen host): the receiver pick stays for later.
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    core.use_manual_address(MANUAL).unwrap();
    engine_runs(&mut core);
    streaming(&mut core, SenderStatus { host_target: true, ..Default::default() });
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
    core.use_receivers().unwrap();
    assert_eq!(
        core.engine().calls.last().map(String::as_str),
        Some("sender_command SelectReceiver(Some(\"Desk Speaker\"))")
    );
    // Until both are applied, the engine's automatic step between them
    // is not followed.
    core.engine.selection.queue.pop();
    core.engine.selection.run();
    assert_eq!(core.state().sender.selected_receiver.as_deref(), Some("Desk Speaker"));
    assert_eq!(saved(&store).receiver.as_deref(), Some("Desk Speaker"));
}

/// Finding: a failed save returned before the engine heard of the pick,
/// so it lived only in memory. The engine gets it anyway and the window
/// shows the error until a write succeeds.
#[test]
fn a_failed_save_still_reaches_the_engine_and_shows_the_error() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    store.failing.store(true, std::sync::atomic::Ordering::Relaxed);
    let state = core.select_receiver(Some("Desk Speaker".into())).unwrap();
    assert!(state.save_error.as_deref().is_some_and(|e| e.contains("disk full")), "{:?}", state.save_error);
    assert_eq!(state.settings.receiver.as_deref(), Some("Desk Speaker"), "in use");
    assert!(core.use_manual_address(MANUAL).unwrap().save_error.is_some());
    assert!(core.use_receivers().unwrap().save_error.is_some());
    assert_eq!(
        core.engine().calls[1..],
        [
            "sender_command SelectReceiver(Some(\"Desk Speaker\"))".to_owned(),
            format!("sender_choose_host Some({MANUAL})"),
            "sender_choose_host None".to_owned(),
            "sender_command SelectReceiver(Some(\"Desk Speaker\"))".to_owned(),
        ]
    );
    // Polls keep showing it.
    assert!(core.state().save_error.is_some());
    assert_eq!(store.saved.lock().unwrap().as_ref().and_then(|s| s.receiver.clone()), None, "nothing written");
    // A phone's Connect that cannot be saved shows it as well.
    phone_connects(&mut core, "Phone ABCD");
    engine_runs(&mut core);
    let state = core.state();
    assert_eq!(state.settings.receiver.as_deref(), Some("Phone ABCD"));
    assert!(state.save_error.is_some());
    // The next write that works clears it and stores everything.
    store.failing.store(false, std::sync::atomic::Ordering::Relaxed);
    let state = core.set_sender_volume(0.5).unwrap();
    assert_eq!(state.save_error, None);
    assert_eq!(saved(&store).receiver.as_deref(), Some("Phone ABCD"));
}

#[test]
fn a_failed_save_while_idle_keeps_the_change_and_shows_the_error() {
    let (mut core, store, _) = core();
    store.failing.store(true, std::sync::atomic::Ordering::Relaxed);
    let state = core.use_manual_address(MANUAL).unwrap();
    assert!(state.internet.use_manual_address);
    assert!(state.save_error.is_some());
    // The start still uses it.
    core.start_sending(None).unwrap();
    assert!(last_start(&core).contains(&format!("host: Some({MANUAL})")));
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
fn the_stats_log_is_a_saved_setting_that_reaches_the_next_start() {
    let (mut core, store, _) = core();
    assert!(!core.settings().stats_log, "off by default");
    core.start_sending(None).unwrap();
    assert!(core.engine().calls[0].contains("stats_log: false"));
    // Turning it on does not restart the running sender (no gap in the audio).
    core.set_stats_log(true).unwrap();
    assert!(saved(&store).stats_log);
    assert_eq!(core.engine().calls.len(), 1, "no restart: {:?}", core.engine().calls);
    core.stop_sender();
    core.start_sending(None).unwrap();
    assert!(core.engine().calls.last().unwrap().contains("stats_log: true"));
    core.set_stats_log(false).unwrap();
    assert!(!saved(&store).stats_log);
}

#[test]
fn detailed_logs_are_a_saved_setting_that_takes_effect_at_once() {
    let (mut core, store, _) = core();
    assert!(!core.settings().diagnostic_logs, "off by default");
    core.set_diagnostic_logs(true).unwrap();
    assert!(saved(&store).diagnostic_logs);
    assert!(core.diagnostic_info().contains(&("Detailed logs".into(), "on".into())));
    assert!(core.engine().calls.is_empty(), "nothing restarts: {:?}", core.engine().calls);
    core.set_diagnostic_logs(false).unwrap();
    assert!(!saved(&store).diagnostic_logs);
}

#[test]
fn the_tap_rate_follows_the_frame_count() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    let mut snapshot = core.engine.sender.clone().unwrap();
    snapshot.status = SenderStatus {
        name: "Desk".into(),
        streaming_to: Some("Phone ABCD".into()),
        frames: 48_000,
        ..Default::default()
    };
    snapshot.at = 10.0;
    core.engine.sender = Some(snapshot.clone());
    core.state();
    snapshot.status.frames = 96_000;
    snapshot.at = 11.0;
    core.engine.sender = Some(snapshot.clone());
    assert_eq!(core.state().sender.tap_frames_per_second, 48_000.0);
    // The same count again (status not refreshed yet): the rate holds.
    snapshot.at = 11.5;
    core.engine.sender = Some(snapshot.clone());
    assert_eq!(core.state().sender.tap_frames_per_second, 48_000.0);
    // The count stops (the capture closed or failed): no rate any more.
    snapshot.at = 14.5;
    core.engine.sender = Some(snapshot.clone());
    assert_eq!(core.state().sender.tap_frames_per_second, 0.0, "a stopped counter is not a rate");
    // (The rate is over the time since the count last moved: 4.5 s here.)
    snapshot.status.frames = 96_000 + 216_000;
    snapshot.at = 15.5;
    core.engine.sender = Some(snapshot.clone());
    assert_eq!(core.state().sender.tap_frames_per_second, 48_000.0, "it moves again");
    core.stop_sender();
    assert_eq!(core.state().sender.tap_frames_per_second, 0.0, "not sending: no rate");
}

#[test]
fn now_playing_buttons_reach_the_running_senders_media_system() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    core.media_command(MediaCommand::PreviousTrack).unwrap();
    core.media_command(MediaCommand::Pause).unwrap();
    core.media_command(MediaCommand::Play).unwrap();
    core.media_command(MediaCommand::NextTrack).unwrap();
    assert_eq!(
        core.engine().calls[1..],
        ["sender_media PreviousTrack", "sender_media Pause", "sender_media Play", "sender_media NextTrack"]
    );
}

#[test]
fn now_playing_buttons_are_refused_without_a_sender_or_with_media_control_off() {
    let (mut core, _, _) = core();
    assert!(core.media_command(MediaCommand::NextTrack).unwrap_err().contains("Nothing to control"));
    core.set_media_control(false).unwrap();
    core.start_sending(None).unwrap();
    assert!(core.media_command(MediaCommand::NextTrack).unwrap_err().contains("Media control is off"));
    assert!(!core.engine().calls.iter().any(|c| c.starts_with("sender_media")), "{:?}", core.engine().calls);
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
    // The engine's own reason, alone when the adapter is there.
    core.engine.sender.as_mut().unwrap().media_error = Some("MediaRemote is missing.".into());
    let view = core.state().media;
    assert_eq!((view.forwarding, view.note.as_deref()), (Some(false), Some("MediaRemote is missing.")));
    // The reason and how to install the missing adapter, both.
    core.engine.media_note = Some("Now Playing needs mediaremote-adapter (from an installed Mac Audio Bridge).".into());
    core.refresh_devices().unwrap();
    assert_eq!(
        core.state().media.note.as_deref(),
        Some("MediaRemote is missing. Now Playing needs mediaremote-adapter (from an installed Mac Audio Bridge).")
    );
    // Another platform: the same sentence from both, said once.
    core.engine.sender.as_mut().unwrap().media_error = Some("Media control is not available on this platform yet.".into());
    core.engine.media_note = Some("Media control is not available on this platform yet.".into());
    core.refresh_devices().unwrap();
    assert_eq!(core.state().media.note.as_deref(), Some("Media control is not available on this platform yet."));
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

/// Finding: the toggle was saved before the restart, which a capture
/// device that went away refuses while the sender runs on with the old
/// media mode, so the window and the next launch disagreed with it.
#[test]
fn a_media_toggle_whose_restart_is_refused_keeps_the_running_mode() {
    let (mut core, store, _) = core();
    core.start_sending(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    let writes = saves(&store);
    core.engine.missing_device = true;
    assert!(core.set_media_control(false).is_err());
    assert_eq!(core.engine().calls.len(), 1, "still the first sender: {:?}", core.engine().calls);
    assert!(core.settings().media_control);
    assert!(core.state().media.enabled);
    assert_eq!(saves(&store), writes, "nothing written");
}

#[test]
fn now_playing_and_its_artwork_come_from_the_running_sender() {
    let (mut core, _, _) = core();
    core.start_sending(None).unwrap();
    let info = NowPlayingInfo {
        album: None,
        app: Some("Player".into()),
        artist: Some("Artist".into()),
        artwork: None,
        can_control: true,
        duration: Some(180.0),
        elapsed: Some(1.0),
        is_playing: true,
        title: "Track".into(),
    };
    let first = vec![0xFF, 0xD8, 0xFF, 0xE0];
    core.engine.picture = Some(first.clone());
    let media = MediaStatus {
        can_control: true,
        problem: None,
        now_playing: Some(info.clone()),
        artwork_key: Some(artwork_key(&first)),
    };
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
    assert_eq!(core.artwork_bytes(&key), Some(&[0xFF, 0xD8, 0xFF, 0xE0][..]), "the native window gets the JPEG itself");
    assert_eq!(core.artwork_bytes("stale"), None);
    let json = serde_json::to_string(&core.state()).unwrap();
    assert!(!json.contains("/9j/4A"), "the picture stays out of the polled state");
    assert_eq!(core.engine().artwork_fetches, 1, "the picture is fetched once per key, not on every poll");

    // New artwork: a new key, the old one is gone.
    core.engine.picture = Some(vec![1, 2, 3]);
    core.engine.sender.as_mut().unwrap().status.media =
        Some(MediaStatus { artwork_key: Some(artwork_key(&[1, 2, 3])), ..media.clone() });
    let new_key = core.state().media.now_playing.unwrap().artwork_key.unwrap();
    assert_ne!(new_key, key);
    assert_eq!(core.artwork(&key), None);
    assert!(core.artwork(&new_key).is_some());

    // The player cannot be controlled, or Now Playing cannot be read.
    core.engine.sender.as_mut().unwrap().status.media =
        Some(MediaStatus { can_control: false, problem: Some("adapter missing".into()), now_playing: None, artwork_key: None });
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

#[test]
fn the_bridge_loopback_is_the_default_capture_device() {
    let (mut core, _, _) = core();
    assert_eq!(core.state().sender.device, "iPhone (Mac Audio Bridge)");
    core.start_sending(None).unwrap();
    let start = core.engine().calls.iter().find(|c| c.starts_with("start_sender")).unwrap().clone();
    assert!(start.contains("device: Some(\"iPhone (Mac Audio Bridge)\")"), "{start}");
}

#[test]
fn without_a_bridge_device_the_default_input_stays() {
    let engine = FakeEngine { missing_device: true, ..Default::default() };
    let mut core = AppCore::new(engine, MemoryStore::default(), FakeLogin::default());
    assert_eq!(core.state().sender.device, "Default input");
    core.start_sending(None).unwrap();
    let start = core.engine().calls.iter().find(|c| c.starts_with("start_sender")).unwrap().clone();
    assert!(start.contains("device: None"), "{start}");
}

#[test]
fn a_saved_device_wins_over_the_bridge_default() {
    let store = MemoryStore {
        initial: Settings { sender_device: Some("Built-in Microphone".into()), ..Settings::default() },
        ..Default::default()
    };
    let mut core = AppCore::new(FakeEngine::default(), store, FakeLogin::default());
    assert_eq!(core.state().sender.device, "Built-in Microphone");
}

#[test]
fn choosing_default_input_on_purpose_is_kept() {
    let (mut core, _, _) = core();
    core.set_capture_device(None).unwrap();
    assert_eq!(core.state().sender.device, "Default input");
    core.set_capture_device(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    core.set_capture_device(None).unwrap();
    core.start_sending(None).unwrap();
    let start = core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).unwrap().clone();
    assert!(start.contains("device: None"), "{start}");
}

// MARK: - Tailnet peers

const FAKE_TAILNET: &str = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{
    "k1":{"ID":"n1","HostName":"peer-a","DNSName":"peer-a.tailnet-example.ts.net.","OS":"android","TailscaleIPs":["100.64.0.10"],"Online":true},
    "k2":{"ID":"n2","HostName":"peer-b","DNSName":"peer-b.tailnet-example.ts.net.","OS":"iOS","TailscaleIPs":["100.64.0.20"],"Online":false}}}"#;

#[test]
fn the_window_lists_tailnet_peers_and_a_pick_is_a_valid_manual_address() {
    let (mut core, store, _) = core();
    assert!(core.state().internet.peers.is_empty(), "no Tailscale answer: no peers");
    core.engine.tailscale_status = bridge_proto::tailscale::TailscaleStatus::parse(FAKE_TAILNET.as_bytes());
    let peers = core.state().internet.peers;
    assert_eq!(peers.iter().map(|p| (p.name.as_str(), p.online)).collect::<Vec<_>>(), [("peer-a", true), ("peer-b", false)]);
    // The window fills the field with the peer's address and presses Use.
    let state = core.use_manual_address(&peers[0].address).unwrap();
    assert_eq!(state.internet.manual_address.as_deref(), Some("100.64.0.10:49000"));
    assert_eq!(saved(&store).manual_address.as_deref(), Some("100.64.0.10:49000"));
    // A tailnet name (short or MagicDNS) is looked up in the peer list and
    // saved as the peer's address; other names are still refused.
    let state = core.use_manual_address("peer-b.tailnet-example.ts.net").unwrap();
    assert_eq!(state.internet.manual_address.as_deref(), Some("100.64.0.20:49000"));
    assert_eq!(core.use_manual_address("PEER-A:50000").unwrap().internet.manual_address.as_deref(), Some("100.64.0.10:50000"));
    let error = core.use_manual_address("elsewhere.example").unwrap_err();
    assert!(error.contains("no device on your tailnet"), "{error}");
    assert!(core.use_manual_address("100.64.0.300").is_err(), "a broken address is still refused");
    assert_eq!(saved(&store).manual_address.as_deref(), Some("100.64.0.10:50000"), "a refused name changes nothing");
}

#[test]
fn the_internet_quality_is_saved_sent_and_used_at_the_next_start() {
    let (mut core, store, _) = core();
    assert_eq!(core.state().internet.internet_quality, "standard");
    assert_eq!(core.state().internet.internet_qualities.len(), 4);
    assert!(core.set_internet_quality("ultra").is_err());
    core.set_internet_quality("saver").unwrap();
    assert_eq!(saved(&store).internet_quality, "saver");
    core.start_sending(None).unwrap();
    let start = core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).unwrap().clone();
    assert!(start.contains("internet_quality: Saver"), "{start}");
    core.set_internet_quality("high").unwrap();
    assert!(core.engine().calls.last().unwrap().contains("SetInternetQuality(High)"));
}

#[test]
fn an_internet_quality_a_phone_picks_is_saved() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    core.state();
    core.engine.sender.as_mut().unwrap().status.internet_quality = InternetQuality::Saver;
    core.state();
    assert_eq!(saved(&store).internet_quality, "saver", "the phone's pick is kept");
    // A pick here is saved at once; the sender may still report the old
    // rung for a poll, which must not undo it.
    core.set_internet_quality("high").unwrap();
    core.state();
    assert_eq!(saved(&store).internet_quality, "high");
    core.engine.sender.as_mut().unwrap().status.internet_quality = InternetQuality::Floor;
    core.stop_sending().unwrap();
    assert_eq!(saved(&store).internet_quality, "floor", "a pick just before the stop");
}

#[test]
fn the_tailnet_address_book_is_kept_across_starts() {
    let (mut core, store, _) = core();
    core.start_sending(None).unwrap();
    let book = std::collections::BTreeMap::from([("Phone ABCD".to_owned(), vec!["100.64.0.20".to_owned()])]);
    core.engine.sender.as_mut().unwrap().status.tailnet_book = book.clone();
    core.state();
    assert_eq!(saved(&store).tailnet_book, book, "a poll saves what the phones said");
    core.stop_sending().unwrap();
    core.start_sending(None).unwrap();
    let start = core.engine().calls.iter().rev().find(|c| c.starts_with("start_sender")).unwrap().clone();
    assert!(start.contains("100.64.0.20"), "the next start is seeded: {start}");
}

#[test]
fn a_start_refused_by_local_network_privacy_says_so() {
    let (mut core, _, _) = core();
    core.engine.fail_start = Some("advertise: discovery backend: registration failed: -65570".into());
    assert!(core.start_sending(None).is_err());
    let permission = core.state().sender.permission.expect("the window says why");
    assert_eq!(permission.kind, "localNetwork");
    core.engine.fail_start = None;
    core.start_sending(None).unwrap();
    assert!(core.state().sender.permission.is_none(), "a start that works clears it");
}

#[test]
fn silence_from_the_bridge_while_an_app_plays_to_it_asks_for_the_recording_permission() {
    let (mut core, _, _) = core();
    core.start_sending(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    core.engine.bridge_playing = Some(true);
    let poll = |core: &mut Core, at: f64, audible: bool| {
        let sender = core.engine.sender.as_mut().unwrap();
        sender.device_label = "iPhone (Mac Audio Bridge)".into();
        sender.status.streaming_to = Some("Phone ABCD".into());
        sender.status.audio_playing = audible;
        sender.at = at;
        core.state().sender.permission
    };
    assert!(poll(&mut core, 1.0, false).is_none(), "the grace runs");
    assert_eq!(poll(&mut core, 4.5, false).map(|p| p.kind).as_deref(), Some("recording"));
    assert!(poll(&mut core, 5.0, true).is_none(), "audio arrives");
}

// MARK: - Bluetooth idle

#[test]
fn bluetooth_idle_is_off_until_toggled_and_the_choice_is_saved() {
    let (mut core, store, _) = core();
    core.engine.bt_supported = true;
    let view = core.state().bluetooth_idle;
    assert!(view.supported && !view.enabled);
    assert_eq!(view.minutes, 10.0);
    assert_eq!(view.status, "Bluetooth idle disconnect: off");
    assert!(core.engine.bt_starts.is_empty(), "nothing starts on its own");

    let view = core.set_bt_idle(true, 25.0).unwrap().bluetooth_idle;
    assert!(view.enabled);
    assert_eq!(view.minutes, 25.0);
    assert_eq!(core.engine.bt_starts, [25.0]);
    assert!(saved(&store).bt_idle_enabled);
    assert_eq!(saved(&store).bt_idle_minutes, 25.0);

    // A new timeout restarts the listener with it.
    core.set_bt_idle(true, 5.0).unwrap();
    assert_eq!(core.engine.bt_starts, [25.0, 5.0]);

    let view = core.set_bt_idle(false, 5.0).unwrap().bluetooth_idle;
    assert!(!view.enabled);
    assert_eq!(core.engine.bt_stops, 1);
    assert!(!saved(&store).bt_idle_enabled);
    assert_eq!(saved(&store).bt_idle_minutes, 5.0, "the timeout is kept");
}

#[test]
fn bluetooth_idle_refuses_a_bad_timeout_and_changes_nothing() {
    let (mut core, store, _) = core();
    for bad in [0.0, 0.5, 241.0, f64::NAN, f64::INFINITY] {
        assert!(core.set_bt_idle(true, bad).is_err(), "{bad}");
    }
    assert!(core.engine.bt_starts.is_empty());
    assert!(store.saved.lock().unwrap().is_none());
}

#[test]
fn a_failed_listener_start_leaves_it_off_and_reports_why() {
    let (mut core, store, _) = core();
    core.engine.bt_fail = Some("no CoreAudio".into());
    assert_eq!(core.set_bt_idle(true, 10.0).unwrap_err(), "no CoreAudio");
    assert!(!saved(&store).bt_idle_enabled);
    assert!(!core.state().bluetooth_idle.enabled);
}

#[test]
fn the_listener_resumes_at_launch_only_when_it_was_left_on() {
    let store = MemoryStore { initial: Settings { bt_idle_enabled: true, bt_idle_minutes: 20.0, ..Settings::default() }, ..MemoryStore::default() };
    let mut resumed: Core = AppCore::new(FakeEngine::default(), store.clone(), FakeLogin::default());
    resumed.engine.bt_supported = true;
    resumed.resume_bt_idle();
    assert_eq!(resumed.engine.bt_starts, [20.0]);

    let (mut idle, _, _) = self::core();
    idle.resume_bt_idle();
    assert!(idle.engine.bt_starts.is_empty());
}

#[test]
fn a_failed_resume_keeps_the_setting_and_shows_the_error() {
    let store = MemoryStore { initial: Settings { bt_idle_enabled: true, ..Settings::default() }, ..MemoryStore::default() };
    let mut core: Core = AppCore::new(FakeEngine::default(), store, FakeLogin::default());
    core.engine.bt_supported = true;
    core.engine.bt_fail = Some("no CoreAudio".into());
    core.resume_bt_idle();
    let view = core.state().bluetooth_idle;
    assert!(view.enabled, "the choice survives a failed start");
    assert_eq!(view.error.as_deref(), Some("no CoreAudio"));
    assert!(view.status.contains("stopped"));
}

#[test]
fn the_menu_line_follows_the_listener() {
    use bt_idle::{IdlePhase, IdleStatus};
    let (mut core, _, _) = core();
    core.engine.bt_supported = true;
    assert_eq!(core.bt_idle_menu_line(), "Bluetooth idle disconnect: off");
    core.set_bt_idle(true, 10.0).unwrap();
    core.engine.bt_report = crate::bt_idle::BtIdleReport {
        running: true,
        status: IdleStatus { phase: IdlePhase::Counting, devices: vec!["Test Headphones".into()], remaining_seconds: Some(300.0) },
        error: None,
    };
    assert_eq!(core.bt_idle_menu_line(), "Test Headphones disconnects in 5 min");
    assert_eq!(core.state().bluetooth_idle.status, "Test Headphones disconnects in 5 min");
}
mod follow;
#[test]
fn the_phone_mic_section_follows_the_senders_mic_report() {
    use bridge_engine::sender_mic::{MicReport, MicStatus};
    let (mut core, _, _) = core();
    // No sender: no section, an empty meter.
    assert!(!core.state().mic.available);
    assert_eq!(core.mic_level(), MicLevelView { db: -60.0, fraction: 0.0 });
    core.start_sending(None).unwrap();
    // A sender without a mic system (not macOS): still no section.
    assert!(!core.state().mic.available);
    let set = |core: &mut Core, status: MicStatus| {
        core.engine.sender.as_mut().unwrap().mic = Some(MicReport { status, ..Default::default() });
    };
    set(&mut core, MicStatus::Off);
    let mic = core.state().mic;
    assert!(mic.available && !mic.meter);
    assert_eq!((mic.text.as_str(), mic.tone.as_str()), ("Mic: off", "off"));
    set(&mut core, MicStatus::InUse { waiting_for: "waiting for the iPhone".into() });
    assert_eq!(core.state().mic.text, "Mic: in use by a call — waiting for the iPhone");
    set(&mut core, MicStatus::Live { phone: "Kasia's iPhone".into(), muted: false });
    let mic = core.state().mic;
    assert!(mic.meter);
    assert_eq!((mic.text.as_str(), mic.tone.as_str()), ("Mic: Kasia's iPhone sending", "live"));
    // The meter reads the level without building a snapshot.
    core.engine.mic_level = 0.1;
    let snapshots = core.engine.sender_snapshots;
    assert_eq!(core.mic_level().db, -20.0);
    assert_eq!(core.engine.sender_snapshots, snapshots);
    core.stop_sending().unwrap();
    assert!(!core.state().mic.available);
    assert_eq!(core.mic_level().fraction, 0.0);
}

fn device(uid: &str, name: &str) -> SoundDevice {
    SoundDevice { uid: uid.into(), name: name.into() }
}

fn mac_sound() -> SystemSoundView {
    SystemSoundView {
        outputs: vec![device("speakers", "MacBook Pro Speakers"), device("bridge", "iPhone (Mac Audio Bridge)")],
        inputs: vec![device("mic", "MacBook Pro Microphone"), device("webcam", "HD Webcam"), device("phone-mic", "iPhone Mic")],
        output: Some("speakers".into()),
        input: Some("mic".into()),
        output_volume: Some(0.5),
    }
}

fn mac_core() -> Core {
    let engine = FakeEngine { sound: Some(mac_sound()), ..Default::default() };
    AppCore::new(engine, MemoryStore::default(), FakeLogin::default())
}

#[test]
fn the_state_shows_the_macs_output_and_input_as_sound_settings_do() {
    let mut core = mac_core();
    let sound = core.state().system_sound.expect("macOS");
    assert_eq!(sound.selected_name(false), Some("MacBook Pro Speakers"));
    assert_eq!(sound.selected_name(true), Some("MacBook Pro Microphone"));
    assert_eq!(sound.inputs.len(), 3, "every input Sound settings offer, the phone's mic too");
    assert!(core.engine().calls.is_empty(), "reading starts nothing");
}

#[test]
fn a_device_picked_here_becomes_the_system_default() {
    let mut core = mac_core();
    let state = core.set_system_device(false, "bridge".into()).unwrap();
    assert_eq!(state.system_sound.as_ref().unwrap().selected_name(false), Some("iPhone (Mac Audio Bridge)"));
    let state = core.set_system_device(true, "webcam".into()).unwrap();
    assert_eq!(state.system_sound.unwrap().selected_name(true), Some("HD Webcam"));
    assert!(core.set_system_device(true, "speakers".into()).is_err(), "an output is not an input");
    assert_eq!(core.state().system_sound.unwrap().selected_name(true), Some("HD Webcam"), "a refused pick changes nothing");
}

#[test]
fn a_sender_on_the_default_input_moves_with_it() {
    let mut core = mac_core();
    core.set_capture_device(None).unwrap();
    core.start_sending(None).unwrap();
    let starts = |core: &Core| core.engine().calls.iter().filter(|c| c.starts_with("start_sender")).count();
    assert_eq!(starts(&core), 1);
    core.state();
    assert_eq!(starts(&core), 1, "an unchanged input restarts nothing");
    core.set_system_device(true, "webcam".into()).unwrap();
    assert_eq!(starts(&core), 2, "picked here: the sender opens the new default input");
    core.engine.sound.as_mut().unwrap().input = Some("mic".into());
    core.state();
    assert_eq!(starts(&core), 3, "changed in System Settings: the same");
    assert!(core.state().sender.running);
}

#[test]
fn a_sender_on_a_named_device_or_not_running_ignores_input_changes() {
    let mut core = mac_core();
    core.set_system_device(true, "webcam".into()).unwrap();
    assert!(!core.engine().calls.iter().any(|c| c.starts_with("start_sender")), "nothing was sending");
    core.start_sending(Some("Built-in Microphone".into())).unwrap();
    core.set_system_device(true, "mic".into()).unwrap();
    let starts = core.engine().calls.iter().filter(|c| c.starts_with("start_sender")).count();
    assert_eq!(starts, 1, "a named device stays");
}

#[test]
fn the_volume_here_is_the_default_outputs() {
    let mut core = mac_core();
    let state = core.set_system_volume(0.3).unwrap();
    assert_eq!(state.system_sound.unwrap().output_volume, Some(0.3));
    assert!(core.set_system_volume(f32::NAN).is_err());
    let state = core.set_system_volume(1.7).unwrap();
    assert_eq!(state.system_sound.unwrap().output_volume, Some(1.0), "clamped");
    core.engine.sound.as_mut().unwrap().output_volume = None;
    assert!(core.set_system_volume(0.2).is_err(), "an output without a volume control refuses");
}
