//! The engine facade: what the app needs from the audio and network side.
//! [`crate::live::LiveEngine`] implements it over `bridge-engine`; tests use
//! a fake, so they never open a device or a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bridge_core::JitterLatencyMode;
use bridge_engine::output_restore::OutputDeviceInfo;
use bridge_engine::sender_control::LocalCommand;
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_mic::MicReport;
use bridge_engine::sender_service::{SenderSelection, SenderStatus};
use bridge_proto::media::MediaCommand;
use bridge_proto::quality::{InternetQuality, StreamQuality};
use bridge_proto::tailscale::TailscaleStatus;

use crate::bt_idle::BtIdleReport;
use crate::model::{CaptureDevice, MacEntry, SystemSoundView};

/// What a sender start needs.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderRequest {
    /// An input device, or an output device to capture what plays there
    /// (`None`: the default input).
    pub device: Option<String>,
    pub quality: StreamQuality,
    pub volume: f32,
    /// The receiver to stream to once visible (`None`: the phone decides).
    pub receiver: Option<String>,
    /// The manual address in use: wins over every receiver.
    pub host: Option<SocketAddr>,
    /// Now Playing and the phone's media commands (a media system).
    pub media_control: bool,
    /// Append the stats and event JSONL files in the log folder.
    pub stats_log: bool,
    /// Automatic mode (macOS with the driver): capture "iPhone (Mac Audio
    /// Bridge)" (`device` is ignored), opened only while streaming, and
    /// stream while it is the Mac's default output; the phone's Connect /
    /// Disconnect switch the output.
    pub follow_output: bool,
    /// What "Switch back" restores, as saved.
    pub remembered_output: Option<OutputDeviceInfo>,
    /// The Internet profile's Opus rung to start with.
    pub internet_quality: InternetQuality,
    /// The saved tailnet address book (receiver service → addresses).
    pub tailnet_book: BTreeMap<String, Vec<String>>,
}

/// The Mac Audio Bridge output on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeOutput {
    /// Not macOS: no virtual output to follow.
    Unsupported,
    /// macOS without the driver.
    Missing,
    Present,
}

/// The output buttons of automatic mode (Swift menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputAction {
    /// "Use iPhone as output".
    UseBridge,
    /// "Switch back to …".
    SwitchBack,
    /// "Resume streaming to iPhone" after a phone's release.
    Resume,
}

/// The sender as the engine sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SenderSnapshot {
    pub status: SenderStatus,
    /// The capture device as opened.
    pub device_label: String,
    /// Visible `_macaudiobridge._udp` receivers.
    pub receivers: Vec<String>,
    /// The preferred control port was taken: another sender (`suite send`
    /// or Mac Audio Bridge) runs on this computer.
    pub other_sender: bool,
    /// The capture device stream reported an error (the receiver gets
    /// silence until the sender restarts).
    pub capture_failed: bool,
    /// Why the sender started without the media system it was asked for
    /// (`None`: it has one, or media control was off).
    pub media_error: Option<String>,
    /// The receiver choice, published as it changes (the status only once
    /// a second).
    pub selection: SenderSelection,
    /// Monotonic seconds when the snapshot was taken (for rates).
    pub at: f64,
    /// The phone microphone (`None`: no mic system on this platform).
    pub mic: Option<MicReport>,
}

/// What a receiver start needs.
#[derive(Clone, Debug, PartialEq)]
pub struct ReceiverRequest {
    /// The Mac by its Bonjour name; `connect` is sent once it answers
    /// (`None`: the first Mac found, hello only).
    pub mac: Option<String>,
    pub latency: JitterLatencyMode,
    pub volume: f32,
}

/// The receiver as the engine sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiverSnapshot {
    pub mac: Option<String>,
    pub connected: bool,
    /// The Mac says it streams to this receiver.
    pub streaming_here: bool,
    /// The Mac says audio is playing there.
    pub mac_playing: bool,
    /// Datagrams arrived within the last second.
    pub receiving: bool,
    pub output_device: Option<String>,
    /// End-to-end playout latency, ms.
    pub latency_ms: Option<f64>,
    pub note: Option<String>,
}

pub trait Engine: Send {
    /// Inputs and outputs (outputs are captured as a loopback).
    fn capture_devices(&self) -> Vec<CaptureDevice>;
    /// Macs (`_macaudiosrc._tcp`) on the network.
    fn macs(&mut self) -> Vec<MacEntry>;

    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String>;
    /// Stops the sender; returns its final selection (`None`: it was not
    /// running), which includes the picks and phone Connects that came
    /// just before the stop.
    fn stop_sender(&mut self) -> Option<SenderSelection>;
    fn sender_command(&mut self, command: LocalCommand);
    /// Streams to `address` over every receiver (`None`: back to the
    /// receivers, automatic).
    fn sender_choose_host(&mut self, address: Option<SocketAddr>);
    /// Previous, play / pause or next for this Mac's player, through the
    /// running sender's media system (the one the phone's commands reach;
    /// no phone needed). No-op without a sender or a media system.
    fn sender_media(&mut self, command: MediaCommand);
    fn sender_snapshot(&mut self) -> Option<SenderSnapshot>;
    /// Whether a sender runs. Cheap: builds no snapshot (the tray asks
    /// every 750 ms).
    fn sender_running(&mut self) -> bool;
    /// The Now Playing picture ([`bridge_engine::sender_service::MediaStatus::artwork_key`]
    /// names it), kept out of the snapshot.
    fn sender_artwork(&mut self) -> Option<std::sync::Arc<Vec<u8>>>;
    /// The level of what a call hears through the phone mic (decaying RMS,
    /// 0...1; 0 when no sender or no mic). Cheap: the meter polls it
    /// several times a second.
    fn sender_mic_level(&mut self) -> f32 {
        0.0
    }
    /// `[left, right]` peaks of what the sender sent since the last call
    /// (after the gain, 0...1; zeros when no sender runs). Cheap: a level
    /// meter polls it several times a second.
    fn sender_send_level(&mut self) -> [f32; 2] {
        [0.0; 2]
    }

    fn start_receiver(&mut self, request: ReceiverRequest) -> Result<(), String>;
    fn stop_receiver(&mut self);
    fn set_receiver_volume(&mut self, volume: f32);
    fn receiver_snapshot(&mut self) -> Option<ReceiverSnapshot>;
    /// Whether a receiver runs (no snapshot built).
    fn receiver_running(&mut self) -> bool;

    /// The last `tailscale status` answer. The first call starts a
    /// background monitor (`Unknown` until its first poll); nothing polls
    /// before the window asks.
    fn tailscale(&mut self) -> TailscaleState;
    /// The last parsed `tailscale status --json` (`None`: not polled yet,
    /// Tailscale absent, or the answer was not a status). Read-only.
    fn tailscale_status(&mut self) -> Option<TailscaleStatus> {
        None
    }
    /// The Mac's output and input as System Settings > Sound shows them
    /// (`None`: not macOS). Cheap: read on every state.
    fn system_sound(&self) -> Option<SystemSoundView> {
        None
    }
    /// Makes the device with `uid` the system default input (`input`) or
    /// output, as picking it in System Settings > Sound does.
    fn set_system_device(&mut self, _input: bool, _uid: &str) -> Result<(), String> {
        Err("This computer's sound devices cannot be changed here.".into())
    }
    /// Sets the default output's volume (0 to 1), as the volume keys do.
    fn set_system_volume(&mut self, _volume: f32) -> Result<(), String> {
        Err("This computer's volume cannot be changed here.".into())
    }
    /// This platform has a Bluetooth idle listener.
    fn bt_idle_supported(&self) -> bool {
        false
    }
    /// Starts (or restarts with a new timeout) the idle Bluetooth listener.
    fn bt_idle_start(&mut self, _minutes: f64) -> Result<(), String> {
        Err("not available on this system".to_owned())
    }
    fn bt_idle_stop(&mut self) {}
    fn bt_idle_report(&mut self) -> BtIdleReport {
        BtIdleReport::default()
    }
    /// Why media control is limited here, before a sender runs (`None`:
    /// Now Playing and commands are expected to work).
    fn media_note(&self) -> Option<String>;

    /// Whether the bridge output exists (a device lookup, no stream).
    fn bridge_output(&mut self) -> BridgeOutput;
    /// The automatic mode's output buttons (no-op without a sender).
    fn sender_output_action(&mut self, action: OutputAction);
    /// Whether an app plays to "iPhone (Mac Audio Bridge)" now
    /// (`DeviceIsRunningSomewhere`; `None`: no such device or not macOS).
    /// Asked only while a stream hears nothing (see [`crate::permissions`]).
    fn bridge_output_playing(&mut self) -> Option<bool> {
        None
    }
    /// Whether the sender streams now (cheap: the tray icon asks every
    /// 750 ms; in automatic mode the sender runs all the time).
    fn sender_streaming(&mut self) -> bool;
}
