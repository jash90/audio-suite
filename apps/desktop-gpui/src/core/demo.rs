//! A stand-in engine and settings store for `--demo` runs and the UI tests:
//! no audio device, no socket, no Bonjour, no files. A started sender finds
//! a phone after a moment and counts packets as time passes, so every state
//! of the Send area and the feed can be seen without hardware.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bridge_engine::sender_control::LocalCommand;
use bridge_engine::sender_output::OutputState;
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::{MediaStatus, SenderSelection, SenderStatus};
use bridge_proto::media::{MediaCommand, NowPlayingInfo};
use bridge_proto::selection::LivenessState;
use suite_desktop_core::driver::{DriverState, DriverView};
use suite_desktop_core::engine::{
    BridgeOutput, Engine, OutputAction, ReceiverRequest, ReceiverSnapshot, SenderRequest, SenderSnapshot,
};
use suite_desktop_core::model::{CaptureDevice, DeviceKind, MacEntry, SoundDevice, SystemSoundView};
use suite_desktop_core::{LoginItem, Settings, SettingsStore};

use crate::core::backend::{CoreBackend, DriverControl};
use suite_desktop_core::AppCore;

/// Placeholder names only (public repository).
pub const DEMO_PHONE: &str = "Test Phone";
pub const DEMO_BRIDGE: &str = "iPhone (Mac Audio Bridge)";
/// Macs streaming on the demo network.
pub const DEMO_MACS: [&str; 2] = ["Test Mac (1)", "Test Mac (2)"];
/// A fake tailnet (invented names, CGNAT test addresses).
const DEMO_TAILNET: &str = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{
    "k1":{"ID":"n1","HostName":"test-phone","DNSName":"test-phone.tailnet-example.ts.net.","OS":"iOS","TailscaleIPs":["100.64.0.10"],"Online":true},
    "k2":{"ID":"n2","HostName":"test-tablet","DNSName":"test-tablet.tailnet-example.ts.net.","OS":"iOS","TailscaleIPs":["100.64.0.20"],"Online":false}}}"#;

struct DemoSender {
    request: SenderRequest,
    started: Instant,
    muted: bool,
    volume: f32,
    quality: bridge_proto::quality::StreamQuality,
    selection: SenderSelection,
    /// Automatic mode: streams only while the output is the bridge.
    follow: bool,
    output_is_ours: bool,
    released: bool,
    /// When the stream (re)started: the phone answers after a moment.
    streaming_since: Instant,
    internet_quality: bridge_proto::quality::InternetQuality,
    /// The demo player: playing or paused, and the track number (0 is the
    /// first), moved by the Now Playing buttons.
    playing: bool,
    track: usize,
}

impl DemoSender {
    fn streaming(&self) -> bool {
        !self.follow || (self.output_is_ours && !self.released)
    }
}

/// What the demo Mac's player plays while sending (no picture): "Demo
/// Track", then "Demo Track 2" and so on after Next.
fn demo_media(playing: bool, track: usize) -> MediaStatus {
    let title = if track == 0 { "Demo Track".to_owned() } else { format!("Demo Track {}", track + 1) };
    MediaStatus {
        can_control: true,
        problem: None,
        now_playing: Some(NowPlayingInfo {
            album: None,
            app: Some("Music".into()),
            artist: Some("Demo Artist".into()),
            artwork: None,
            can_control: true,
            duration: Some(215.0),
            elapsed: None,
            is_playing: playing,
            title,
        }),
        artwork_key: None,
    }
}

/// The installed driver version, shared by the demo engine (the bridge
/// output exists) and the demo driver (install and remove).
pub type DriverFlag = Arc<Mutex<Option<&'static str>>>;

/// The fake engine. `phone_answers: false` makes a started sender lose its
/// phone (the "no answer" problem) for screenshots and tests.
pub struct DemoEngine {
    sender: Option<DemoSender>,
    driver: DriverFlag,
    receiver: Option<ReceiverSnapshot>,
    pub phone_answers: bool,
    /// Seconds after start before the phone connects.
    pub connect_after: f64,
    /// The Bluetooth idle listener (on: its timeout); it never touches a device.
    bt_idle: Option<f64>,
    /// The Mac's default input (a demo UID).
    sound_input: String,
    /// The Mac's output volume.
    sound_volume: f32,
}

const DEMO_SPEAKERS_UID: &str = "demo-speakers";
const DEMO_BRIDGE_UID: &str = "demo-bridge";

impl Default for DemoEngine {
    fn default() -> Self {
        Self::with_driver(Arc::new(Mutex::new(Some(DEMO_DRIVER_VERSION))))
    }
}

impl DemoEngine {
    pub fn with_driver(driver: DriverFlag) -> Self {
        Self {
            sender: None,
            driver,
            receiver: None,
            phone_answers: true,
            connect_after: 1.5,
            bt_idle: None,
            sound_input: "demo-mic".into(),
            sound_volume: 0.6,
        }
    }
}

impl Engine for DemoEngine {
    fn capture_devices(&self) -> Vec<CaptureDevice> {
        vec![
            CaptureDevice { name: "Built-in Microphone".into(), kind: DeviceKind::Input, bridge: false },
            CaptureDevice { name: DEMO_BRIDGE.into(), kind: DeviceKind::Output, bridge: true },
            CaptureDevice { name: "Built-in Speakers".into(), kind: DeviceKind::Output, bridge: false },
        ]
    }

    fn system_sound(&self) -> Option<SystemSoundView> {
        let device = |uid: &str, name: &str| SoundDevice { uid: uid.into(), name: name.into() };
        let ours = self.sender.as_ref().is_some_and(|s| s.output_is_ours);
        Some(SystemSoundView {
            outputs: vec![device(DEMO_SPEAKERS_UID, "Built-in Speakers"), device(DEMO_BRIDGE_UID, DEMO_BRIDGE)],
            inputs: vec![device("demo-mic", "Built-in Microphone"), device("demo-usb", "USB Microphone")],
            output: Some(if ours { DEMO_BRIDGE_UID } else { DEMO_SPEAKERS_UID }.into()),
            input: Some(self.sound_input.clone()),
            output_volume: Some(self.sound_volume),
        })
    }

    fn set_system_volume(&mut self, volume: f32) -> Result<(), String> {
        self.sound_volume = volume;
        Ok(())
    }

    fn set_system_device(&mut self, input: bool, uid: &str) -> Result<(), String> {
        if input {
            self.sound_input = uid.into();
        } else {
            // As the Sound menu does in automatic mode.
            self.sender_output_action(if uid == DEMO_BRIDGE_UID { OutputAction::UseBridge } else { OutputAction::SwitchBack });
        }
        Ok(())
    }

    fn macs(&mut self) -> Vec<MacEntry> {
        DEMO_MACS.iter().map(|name| MacEntry { name: (*name).into(), this_computer: false }).collect()
    }

    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String> {
        let selection = SenderSelection { receiver: request.receiver.clone(), ..Default::default() };
        let follow = request.follow_output;
        self.sender = Some(DemoSender {
            volume: request.volume,
            quality: request.quality,
            internet_quality: request.internet_quality,
            request,
            started: Instant::now(),
            muted: false,
            selection,
            follow,
            output_is_ours: false,
            released: false,
            streaming_since: Instant::now(),
            playing: true,
            track: 0,
        });
        Ok(())
    }

    fn stop_sender(&mut self) -> Option<SenderSelection> {
        self.sender.take().map(|s| s.selection)
    }

    fn sender_command(&mut self, command: LocalCommand) {
        let Some(sender) = &mut self.sender else { return };
        match command {
            LocalCommand::SetVolume(v) => sender.volume = v,
            LocalCommand::SetMuted(m) => sender.muted = m,
            LocalCommand::SetQuality(q) => sender.quality = q,
            LocalCommand::SelectReceiver(r) => {
                sender.selection.receiver = r;
                sender.selection.generation += 1;
            }
            LocalCommand::SetInternetQuality(q) => sender.internet_quality = q,
        }
    }

    fn sender_media(&mut self, command: MediaCommand) {
        let Some(sender) = &mut self.sender else { return };
        match command {
            MediaCommand::Play => sender.playing = true,
            MediaCommand::Pause => sender.playing = false,
            MediaCommand::TogglePlayPause => sender.playing = !sender.playing,
            MediaCommand::NextTrack => sender.track += 1,
            MediaCommand::PreviousTrack => sender.track = sender.track.saturating_sub(1),
        }
    }

    fn sender_choose_host(&mut self, address: Option<std::net::SocketAddr>) {
        let Some(sender) = &mut self.sender else { return };
        sender.selection.host = address.map(|a| a.to_string());
        sender.selection.generation += 1;
    }

    fn sender_mic_level(&mut self) -> f32 {
        // A slow wobble, so a shown meter moves.
        self.sender.as_ref().map_or(0.0, |s| 0.05 + 0.04 * (s.started.elapsed().as_secs_f32() * 3.0).sin())
    }

    fn tailscale_status(&mut self) -> Option<bridge_proto::tailscale::TailscaleStatus> {
        bridge_proto::tailscale::TailscaleStatus::parse(DEMO_TAILNET.as_bytes())
    }

    fn sender_snapshot(&mut self) -> Option<SenderSnapshot> {
        let sender = self.sender.as_ref()?;
        let elapsed = sender.started.elapsed().as_secs_f64();
        let connected = sender.streaming() && sender.streaming_since.elapsed().as_secs_f64() >= self.connect_after;
        let answering = connected && self.phone_answers;
        let datagrams = if answering { ((elapsed - self.connect_after) * 50.0) as u64 } else { 0 };
        let bytes = datagrams * 520;
        let status = SenderStatus {
            name: "Demo Mac".into(),
            streaming_to: connected.then(|| DEMO_PHONE.to_owned()),
            link: connected.then_some(if answering { LivenessState::Alive } else { LivenessState::NoResponse }),
            quality: sender.quality,
            internet_quality: sender.internet_quality,
            volume: sender.volume,
            muted: sender.muted,
            phones: if connected { vec![DEMO_PHONE.into()] } else { Vec::new() },
            datagrams,
            audio_playing: answering,
            session_bytes: bytes,
            megabytes_per_hour: if answering { 86.4 } else { 0.0 },
            tailscale: TailscaleState::Running,
            path: connected.then_some(bridge_proto::quality::StreamPath::Local),
            released: sender.released,
            output: sender.follow.then(|| OutputState {
                follow_default: true,
                driver_installed: true,
                output_is_ours: sender.output_is_ours,
                default_output_name: Some(if sender.output_is_ours { DEMO_BRIDGE.into() } else { "Built-in Speakers".into() }),
                ..Default::default()
            }),
            media: sender.streaming().then(|| demo_media(sender.playing, sender.track)),
            ..Default::default()
        };
        Some(SenderSnapshot {
            status,
            device_label: sender.request.device.clone().unwrap_or_else(|| "Default input".into()),
            receivers: vec![DEMO_PHONE.into()],
            selection: sender.selection.clone(),
            at: elapsed,
            ..Default::default()
        })
    }

    fn sender_running(&mut self) -> bool {
        self.sender.is_some()
    }

    /// A moving stand-in level while the demo phone listens (no audio is
    /// played or captured): two slow waves, scaled by the volume.
    fn sender_send_level(&mut self) -> [f32; 2] {
        let Some(sender) = self.sender.as_ref() else { return [0.0; 2] };
        let since = sender.streaming_since.elapsed().as_secs_f64();
        if !sender.streaming() || !self.phone_answers || since < self.connect_after || sender.muted {
            return [0.0; 2];
        }
        let t = sender.started.elapsed().as_secs_f32();
        let wave = |phase: f32| 0.55 + 0.25 * (t * 1.7 + phase).sin() + 0.12 * (t * 9.3 + 2.0 * phase).sin();
        [wave(0.0), wave(1.3)].map(|v| (v * sender.volume).clamp(0.0, 1.0))
    }

    fn sender_artwork(&mut self) -> Option<Arc<Vec<u8>>> {
        None
    }

    fn start_receiver(&mut self, request: ReceiverRequest) -> Result<(), String> {
        // The demo Mac answers at once and streams here.
        self.receiver = Some(ReceiverSnapshot {
            mac: request.mac,
            connected: true,
            streaming_here: true,
            mac_playing: true,
            receiving: true,
            output_device: Some("Built-in Speakers".into()),
            latency_ms: Some(80.0),
            note: None,
        });
        Ok(())
    }

    fn stop_receiver(&mut self) {
        self.receiver = None;
    }

    fn set_receiver_volume(&mut self, _volume: f32) {}

    fn receiver_snapshot(&mut self) -> Option<ReceiverSnapshot> {
        self.receiver.clone()
    }

    fn receiver_running(&mut self) -> bool {
        self.receiver.is_some()
    }

    fn tailscale(&mut self) -> TailscaleState {
        TailscaleState::Running
    }

    fn media_note(&self) -> Option<String> {
        None
    }

    fn bridge_output(&mut self) -> BridgeOutput {
        match *self.driver.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(_) => BridgeOutput::Present,
            None => BridgeOutput::Missing,
        }
    }

    fn sender_output_action(&mut self, action: OutputAction) {
        let Some(sender) = &mut self.sender else { return };
        match action {
            OutputAction::UseBridge => {
                sender.output_is_ours = true;
                sender.released = false;
            }
            OutputAction::SwitchBack => sender.output_is_ours = false,
            OutputAction::Resume => sender.released = false,
        }
        sender.streaming_since = Instant::now();
    }

    fn sender_streaming(&mut self) -> bool {
        self.sender.as_ref().is_some_and(DemoSender::streaming)
    }

    fn bt_idle_supported(&self) -> bool {
        true
    }

    fn bt_idle_start(&mut self, minutes: f64) -> Result<(), String> {
        self.bt_idle = Some(minutes);
        Ok(())
    }

    fn bt_idle_stop(&mut self) {
        self.bt_idle = None;
    }

    fn bt_idle_report(&mut self) -> suite_desktop_core::bt_idle::BtIdleReport {
        suite_desktop_core::bt_idle::BtIdleReport { running: self.bt_idle.is_some(), ..Default::default() }
    }
}

/// Settings kept in memory.
#[derive(Clone, Default)]
pub struct MemoryStore {
    saved: Arc<Mutex<Option<Settings>>>,
}

impl MemoryStore {
    pub fn with(settings: Settings) -> Self {
        Self { saved: Arc::new(Mutex::new(Some(settings))) }
    }
}

impl SettingsStore for MemoryStore {
    fn load(&self) -> Settings {
        self.saved.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
    }

    fn save(&self, settings: &Settings) -> io::Result<()> {
        *self.saved.lock().unwrap_or_else(|e| e.into_inner()) = Some(settings.clone());
        Ok(())
    }
}

/// "Launch at login" kept in memory: demo runs never register a login item.
#[derive(Default)]
pub struct DemoLoginItem {
    pub enabled: bool,
}

impl LoginItem for DemoLoginItem {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.enabled = enabled;
        Ok(())
    }

    /// Nothing to allow in a demo run: opens nothing.
    fn open_settings(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A driver that installs instantly and never asks for a password.
pub struct DemoDriver {
    installed: DriverFlag,
}

impl DemoDriver {
    /// `installed`: the version present at start (`None`: missing).
    pub fn new(installed: Option<&'static str>) -> Self {
        Self { installed: Arc::new(Mutex::new(installed)) }
    }

    pub fn flag(&self) -> DriverFlag {
        self.installed.clone()
    }
}

pub type DemoBackend = CoreBackend<DemoEngine, MemoryStore, DemoLoginItem>;

/// A demo backend: `installed` driver version (`None`: missing), and
/// automatic mode on or off (the real default is on).
pub fn backend(installed: Option<&'static str>, automatic: bool) -> DemoBackend {
    let driver = DemoDriver::new(installed);
    let engine = DemoEngine::with_driver(driver.flag());
    let settings = Settings { follow_output: automatic, ..Settings::default() };
    let mut core = AppCore::new(engine, MemoryStore::with(settings), DemoLoginItem::default());
    core.launch();
    CoreBackend::new(core, Box::new(driver)).with_services(crate::core::demo_services::services())
}

/// [`backend`] with the demo engine tuned first (a phone that answers at
/// once, or never), for tests and screenshots of a given state.
pub fn backend_with(installed: Option<&'static str>, automatic: bool, tune: impl FnOnce(&mut DemoEngine)) -> DemoBackend {
    let driver = DemoDriver::new(installed);
    let mut engine = DemoEngine::with_driver(driver.flag());
    tune(&mut engine);
    let settings = Settings { follow_output: automatic, ..Settings::default() };
    let mut core = AppCore::new(engine, MemoryStore::with(settings), DemoLoginItem::default());
    core.launch();
    CoreBackend::new(core, Box::new(driver)).with_services(crate::core::demo_services::services())
}

const DEMO_DRIVER_VERSION: &str = "1.1";

impl DriverControl for DemoDriver {
    fn status(&self) -> DriverView {
        let installed = *self.installed.lock().unwrap_or_else(|e| e.into_inner());
        let state = match installed {
            None => DriverState::Missing,
            Some(v) if v == DEMO_DRIVER_VERSION => DriverState::Current,
            Some(_) => DriverState::Outdated,
        };
        DriverView {
            state,
            installed: installed.map(str::to_owned),
            bundled: Some(DEMO_DRIVER_VERSION.into()),
            can_install: matches!(state, DriverState::Missing | DriverState::Outdated),
            can_remove: installed.is_some(),
        }
    }

    fn install(&self) -> Result<DriverView, String> {
        *self.installed.lock().unwrap_or_else(|e| e.into_inner()) = Some(DEMO_DRIVER_VERSION);
        Ok(self.status())
    }

    fn remove(&self) -> Result<DriverView, String> {
        *self.installed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(self.status())
    }
}
