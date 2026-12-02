//! The commands the window calls, as plain functions over an [`Engine`], a
//! [`SettingsStore`] and a [`LoginItem`]. The Tauri shell wraps each in a
//! `#[tauri::command]`; tests call them directly with fakes.
//!
//! Nothing starts on its own: the sender and the receiver run only after
//! the user starts them, and the login item changes only when toggled.

use bridge_core::JitterLatencyMode;
use bridge_engine::sender_control::LocalCommand;
use bridge_proto::quality::StreamQuality;

use crate::engine::{Engine, ReceiverRequest, SenderRequest};
use crate::model::{
    latency_choices, parse_latency, quality_choices, rate, ReceiverView, SenderView, UiState,
};
use crate::model::CaptureDevice;
use crate::settings::{Settings, SettingsStore};

/// "Launch at login" (the Tauri autostart plugin in the app).
pub trait LoginItem: Send {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String>;
}

pub struct AppCore<E, S, L> {
    engine: E,
    store: S,
    login: L,
    settings: Settings,
    /// The capture devices, enumerated on demand ([`AppCore::refresh_devices`]):
    /// listing them walks CoreAudio, which must not run on every poll.
    devices: Option<Vec<CaptureDevice>>,
    /// Last datagram count and time, for packets per second.
    last_datagrams: Option<(u64, f64)>,
    packets_per_second: f64,
}

pub type CommandResult = Result<UiState, String>;

fn volume(value: f32) -> Result<f32, String> {
    if value.is_finite() {
        Ok(value.clamp(0.0, 1.0))
    } else {
        Err("volume must be a number from 0 to 1".into())
    }
}

fn name(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl<E: Engine, S: SettingsStore, L: LoginItem> AppCore<E, S, L> {
    pub fn new(engine: E, store: S, login: L) -> Self {
        let settings = store.load().sanitized();
        Self { engine, store, login, settings, devices: None, last_datagrams: None, packets_per_second: 0.0 }
    }

    pub fn engine(&self) -> &E {
        &self.engine
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn save(&self) -> Result<(), String> {
        self.store.save(&self.settings).map_err(|e| format!("saving settings: {e}"))
    }

    fn quality(&self) -> StreamQuality {
        self.settings.quality().unwrap_or_default()
    }

    fn latency(&self) -> JitterLatencyMode {
        parse_latency(&self.settings.latency).unwrap_or(JitterLatencyMode::Balanced)
    }

    fn sending(&mut self) -> bool {
        self.engine.sender_snapshot().is_some()
    }

    fn receiving(&mut self) -> bool {
        self.engine.receiver_snapshot().is_some()
    }

    // MARK: - State

    /// Whether the sender and the receiver are running, as `(sending,
    /// receiving)`. Cheap: no discovery, no device scan, no rate bookkeeping
    /// (the tray polls this while the window may never open).
    pub fn activity(&mut self) -> (bool, bool) {
        (self.engine.sender_snapshot().is_some(), self.engine.receiver_snapshot().is_some())
    }

    pub fn state(&mut self) -> UiState {
        let sender = self.sender_view();
        let receiver = self.receiver_view();
        UiState {
            sender,
            receiver,
            settings: self.settings.clone(),
            capture_devices: self.devices(),
            qualities: quality_choices(),
            latencies: latency_choices(),
        }
    }

    fn devices(&mut self) -> Vec<CaptureDevice> {
        if self.devices.is_none() {
            self.devices = Some(self.engine.capture_devices());
        }
        self.devices.clone().unwrap_or_default()
    }

    /// Enumerates the capture devices again (window opened, refresh asked,
    /// or a start that names a device).
    pub fn refresh_devices(&mut self) -> CommandResult {
        self.devices = Some(self.engine.capture_devices());
        Ok(self.state())
    }

    fn sender_view(&mut self) -> SenderView {
        let selected_receiver = self.settings.receiver.clone();
        let Some(snapshot) = self.engine.sender_snapshot() else {
            self.last_datagrams = None;
            self.packets_per_second = 0.0;
            return SenderView {
                device: self.settings.sender_device.clone().unwrap_or_else(|| "Default input".into()),
                quality: self.settings.quality.clone(),
                volume: self.settings.sender_volume,
                selected_receiver,
                ..SenderView::default()
            };
        };
        let status = &snapshot.status;
        let current = (status.datagrams, snapshot.at);
        // The status refreshes once a second: keep the last rate until the
        // count moves on.
        if !matches!(self.last_datagrams, Some((count, _)) if count == current.0) {
            if self.last_datagrams.is_some() {
                self.packets_per_second = rate(self.last_datagrams, current);
            }
            self.last_datagrams = Some(current);
        }
        let warning = if snapshot.capture_failed {
            Some("The capture device stopped; stop and start sending again.".to_owned())
        } else if snapshot.other_sender {
            Some("Another sender (suite send or Mac Audio Bridge) runs on this Mac; stop one of them.".to_owned())
        } else if status.send_errors > 0 {
            Some(format!("{} datagrams were refused by the network.", status.send_errors))
        } else {
            None
        };
        SenderView {
            running: true,
            name: status.name.clone(),
            device: snapshot.device_label.clone(),
            streaming_to: status.streaming_to.clone(),
            link: status.link.map(|l| l.raw_value().to_owned()),
            quality: status.quality.raw_value().to_owned(),
            volume: status.volume,
            muted: status.muted,
            phones: status.phones.clone(),
            receivers: snapshot.receivers.clone(),
            selected_receiver,
            audio_playing: status.audio_playing,
            packets_per_second: if status.streaming_to.is_some() { self.packets_per_second } else { 0.0 },
            kilobytes_per_second: status.megabytes_per_hour / 3.6,
            session_megabytes: status.session_bytes as f64 / 1e6,
            megabytes_per_hour: status.megabytes_per_hour,
            warning,
        }
    }

    fn receiver_view(&mut self) -> ReceiverView {
        let macs = self.engine.macs();
        let base = ReceiverView {
            latency: self.settings.latency.clone(),
            volume: self.settings.receiver_volume,
            mac: self.settings.source_mac.clone(),
            macs,
            ..ReceiverView::default()
        };
        let Some(snapshot) = self.engine.receiver_snapshot() else { return base };
        ReceiverView {
            running: true,
            mac: snapshot.mac.or(base.mac.clone()),
            connected: snapshot.connected,
            streaming_here: snapshot.streaming_here,
            mac_playing: snapshot.mac_playing,
            receiving: snapshot.receiving,
            output_device: snapshot.output_device,
            latency_ms: snapshot.latency_ms,
            note: snapshot.note,
            ..base
        }
    }

    // MARK: - Sender

    fn sender_request(&self) -> SenderRequest {
        SenderRequest {
            device: self.settings.sender_device.clone(),
            quality: self.quality(),
            volume: self.settings.sender_volume,
            receiver: self.settings.receiver.clone(),
        }
    }

    /// Starts streaming this computer's audio (a running sender restarts
    /// with the new device).
    pub fn start_sending(&mut self, device: Option<String>) -> CommandResult {
        let device = name(device);
        // A named device that is gone is an error, never a silent fall
        // back to the default input (the microphone); the saved pick stays.
        if let Some(wanted) = &device {
            self.devices = Some(self.engine.capture_devices());
            if !self.devices().iter().any(|d| &d.name == wanted) {
                return Err(format!("The capture device \"{wanted}\" is not available; connect it or pick another."));
            }
        }
        self.settings.sender_device = device;
        self.save()?;
        // A restart keeps the session's mute (volume and quality are in the settings).
        let muted = self.engine.sender_snapshot().is_some_and(|s| s.status.muted);
        if self.sending() {
            self.engine.stop_sender();
        }
        self.last_datagrams = None;
        self.engine.start_sender(self.sender_request())?;
        if muted {
            self.engine.sender_command(LocalCommand::SetMuted(true));
        }
        Ok(self.state())
    }

    pub fn stop_sending(&mut self) -> CommandResult {
        self.engine.stop_sender();
        Ok(self.state())
    }

    /// The capture device for the next start; restarts a running sender.
    pub fn set_capture_device(&mut self, device: Option<String>) -> CommandResult {
        if self.sending() {
            return self.start_sending(device);
        }
        self.settings.sender_device = name(device);
        self.save()?;
        Ok(self.state())
    }

    pub fn set_sender_volume(&mut self, value: f32) -> CommandResult {
        let value = volume(value)?;
        self.settings.sender_volume = value;
        self.save()?;
        if self.sending() {
            self.engine.sender_command(LocalCommand::SetVolume(value));
        }
        Ok(self.state())
    }

    /// Mute lasts for the session (as on the phone); not persisted.
    pub fn set_sender_muted(&mut self, muted: bool) -> CommandResult {
        if !self.sending() {
            return Err("not sending".into());
        }
        self.engine.sender_command(LocalCommand::SetMuted(muted));
        Ok(self.state())
    }

    pub fn set_quality(&mut self, raw: &str) -> CommandResult {
        let quality = StreamQuality::from_raw_value(raw)
            .filter(|q| StreamQuality::LAN_CHOICES.contains(q))
            .ok_or_else(|| format!("unknown quality \"{raw}\""))?;
        self.settings.quality = quality.raw_value().to_owned();
        self.save()?;
        if self.sending() {
            self.engine.sender_command(LocalCommand::SetQuality(quality));
        }
        Ok(self.state())
    }

    /// The receiver to stream to (`None`: automatic, the phone decides).
    pub fn select_receiver(&mut self, receiver: Option<String>) -> CommandResult {
        let receiver = name(receiver);
        self.settings.receiver = receiver.clone();
        self.save()?;
        if self.sending() {
            self.engine.sender_command(LocalCommand::SelectReceiver(receiver));
        }
        Ok(self.state())
    }

    // MARK: - Receiver

    fn receiver_request(&self) -> ReceiverRequest {
        ReceiverRequest {
            mac: self.settings.source_mac.clone(),
            latency: self.latency(),
            volume: self.settings.receiver_volume,
        }
    }

    /// Plays a Mac here (a running receiver switches to it).
    pub fn start_receiving(&mut self, mac: Option<String>) -> CommandResult {
        self.settings.source_mac = name(mac);
        self.save()?;
        if self.receiving() {
            self.engine.stop_receiver();
        }
        self.engine.start_receiver(self.receiver_request())?;
        Ok(self.state())
    }

    pub fn stop_receiving(&mut self) -> CommandResult {
        self.engine.stop_receiver();
        Ok(self.state())
    }

    pub fn set_receiver_volume(&mut self, value: f32) -> CommandResult {
        let value = volume(value)?;
        self.settings.receiver_volume = value;
        self.save()?;
        if self.receiving() {
            self.engine.set_receiver_volume(value);
        }
        Ok(self.state())
    }

    /// The jitter buffer is sized at start, so a running receiver restarts.
    pub fn set_latency(&mut self, raw: &str) -> CommandResult {
        let mode = parse_latency(raw).ok_or_else(|| format!("unknown latency \"{raw}\""))?;
        let changed = mode != self.latency();
        self.settings.latency = crate::model::latency_name(mode).to_owned();
        self.save()?;
        if changed && self.receiving() {
            self.engine.stop_receiver();
            self.engine.start_receiver(self.receiver_request())?;
        }
        Ok(self.state())
    }

    // MARK: - App

    pub fn set_launch_at_login(&mut self, enabled: bool) -> CommandResult {
        self.login.set_enabled(enabled)?;
        self.settings.launch_at_login = enabled;
        self.save()?;
        Ok(self.state())
    }

    /// Stops both sides (quit).
    pub fn shutdown(&mut self) {
        self.engine.stop_sender();
        self.engine.stop_receiver();
    }
}

#[cfg(test)]
mod tests;
