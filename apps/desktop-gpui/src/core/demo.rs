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
use bridge_engine::sender_service::{SenderSelection, SenderStatus};
use bridge_proto::selection::LivenessState;
use suite_desktop_core::driver::{DriverState, DriverView};
use suite_desktop_core::engine::{
    BridgeOutput, Engine, OutputAction, ReceiverRequest, ReceiverSnapshot, SenderRequest, SenderSnapshot,
};
use suite_desktop_core::model::{CaptureDevice, DeviceKind, MacEntry};
use suite_desktop_core::{LoginItem, Settings, SettingsStore};

use crate::core::backend::{CoreBackend, DriverControl};
use suite_desktop_core::AppCore;

/// Placeholder names only (public repository).
pub const DEMO_PHONE: &str = "Test Phone";
pub const DEMO_BRIDGE: &str = "iPhone (Mac Audio Bridge)";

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
}

impl DemoSender {
    fn streaming(&self) -> bool {
        !self.follow || (self.output_is_ours && !self.released)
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
}

impl Default for DemoEngine {
    fn default() -> Self {
        Self::with_driver(Arc::new(Mutex::new(Some(DEMO_DRIVER_VERSION))))
    }
}

impl DemoEngine {
    pub fn with_driver(driver: DriverFlag) -> Self {
        Self { sender: None, driver, receiver: None, phone_answers: true, connect_after: 1.5 }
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

    fn macs(&mut self) -> Vec<MacEntry> {
        Vec::new()
    }

    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String> {
        let selection = SenderSelection { receiver: request.receiver.clone(), ..Default::default() };
        let follow = request.follow_output;
        self.sender = Some(DemoSender {
            volume: request.volume,
            quality: request.quality,
            request,
            started: Instant::now(),
            muted: false,
            selection,
            follow,
            output_is_ours: false,
            released: false,
            streaming_since: Instant::now(),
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
        }
    }

    fn sender_choose_host(&mut self, _address: Option<std::net::SocketAddr>) {}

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
        self.receiver = Some(ReceiverSnapshot { mac: request.mac, ..Default::default() });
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

/// "Launch at login" is not wired up in the native window yet.
pub struct NoLoginItem;

impl LoginItem for NoLoginItem {
    fn set_enabled(&mut self, _enabled: bool) -> Result<(), String> {
        Err("Launch at login is not available in this window yet; use the tray app's Settings.".into())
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

pub type DemoBackend = CoreBackend<DemoEngine, MemoryStore, NoLoginItem>;

/// A demo backend: `installed` driver version (`None`: missing), and
/// automatic mode on or off (the real default is on).
pub fn backend(installed: Option<&'static str>, automatic: bool) -> DemoBackend {
    let driver = DemoDriver::new(installed);
    let engine = DemoEngine::with_driver(driver.flag());
    let settings = Settings { follow_output: automatic, ..Settings::default() };
    let mut core = AppCore::new(engine, MemoryStore::with(settings), NoLoginItem);
    core.launch();
    CoreBackend::new(core, Box::new(driver))
}

/// [`backend`] with the demo engine tuned first (a phone that answers at
/// once, or never), for tests and screenshots of a given state.
pub fn backend_with(installed: Option<&'static str>, automatic: bool, tune: impl FnOnce(&mut DemoEngine)) -> DemoBackend {
    let driver = DemoDriver::new(installed);
    let mut engine = DemoEngine::with_driver(driver.flag());
    tune(&mut engine);
    let settings = Settings { follow_output: automatic, ..Settings::default() };
    let mut core = AppCore::new(engine, MemoryStore::with(settings), NoLoginItem);
    core.launch();
    CoreBackend::new(core, Box::new(driver))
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
