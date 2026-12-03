//! A stand-in engine and settings store for `--demo` runs and the UI tests:
//! no audio device, no socket, no Bonjour, no files. A started sender finds
//! a phone after a moment and counts packets as time passes, so every state
//! of the Send area and the feed can be seen without hardware.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bridge_engine::sender_control::LocalCommand;
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::{SenderSelection, SenderStatus};
use bridge_proto::selection::LivenessState;
use suite_desktop_core::driver::{DriverState, DriverView};
use suite_desktop_core::engine::{Engine, ReceiverRequest, ReceiverSnapshot, SenderRequest, SenderSnapshot};
use suite_desktop_core::model::{CaptureDevice, DeviceKind, MacEntry};
use suite_desktop_core::{LoginItem, Settings, SettingsStore};

use crate::core::backend::DriverControl;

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
}

/// The fake engine. `phone_answers: false` makes a started sender lose its
/// phone (the "no answer" problem) for screenshots and tests.
pub struct DemoEngine {
    sender: Option<DemoSender>,
    receiver: Option<ReceiverSnapshot>,
    pub phone_answers: bool,
    /// Seconds after start before the phone connects.
    pub connect_after: f64,
}

impl Default for DemoEngine {
    fn default() -> Self {
        Self { sender: None, receiver: None, phone_answers: true, connect_after: 1.5 }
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
        self.sender = Some(DemoSender {
            volume: request.volume,
            quality: request.quality,
            request,
            started: Instant::now(),
            muted: false,
            selection,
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
        let connected = elapsed >= self.connect_after;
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
}

/// Settings kept in memory.
#[derive(Clone, Default)]
pub struct MemoryStore {
    saved: Arc<Mutex<Option<Settings>>>,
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
    installed: Mutex<Option<&'static str>>,
}

impl DemoDriver {
    /// `installed`: the version present at start (`None`: missing).
    pub fn new(installed: Option<&'static str>) -> Self {
        Self { installed: Mutex::new(installed) }
    }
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
