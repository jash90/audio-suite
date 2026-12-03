//! The commands the window calls, as plain functions over an [`Engine`], a
//! [`SettingsStore`] and a [`LoginItem`]. The Tauri shell wraps each in a
//! `#[tauri::command]`; tests call them directly with fakes.
//!
//! Nothing starts on its own: the sender and the receiver run only after
//! the user starts them, and the login item changes only when toggled.

use bridge_core::JitterLatencyMode;
use bridge_engine::sender_control::LocalCommand;
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::SenderSelection;
use bridge_proto::quality::StreamQuality;

use crate::engine::{Engine, ReceiverRequest, SenderRequest, SenderSnapshot};
use crate::model::{
    artwork_key, jpeg_data_url, latency_choices, parse_latency, path_view, quality_choices, rate, tailscale_view,
    InternetView, MediaView, NowPlayingView, ReceiverView, SenderView, UiState,
};
use crate::model::{CaptureDevice, DeviceKind};
use crate::peers::peer_views;
use crate::settings::{parse_manual_address, Settings, SettingsStore};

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
    /// [`Engine::media_note`], asked again when the window opens
    /// ([`AppCore::refresh_devices`]), not on every poll.
    media_note: Option<Option<String>>,
    /// The [`SenderSelection::generation`] the settings follow (`None`:
    /// no sender running).
    selection_seen: Option<u64>,
    /// Why the last settings write failed (`None`: it succeeded).
    save_error: Option<String>,
    /// Why the Bluetooth idle listener could not start at launch.
    bt_idle_error: Option<String>,
    /// The Now Playing artwork last shown: its key and the JPEG.
    artwork: Option<(String, Vec<u8>)>,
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

/// The engine's reason and the install hint as one note; the same
/// sentence (another platform: both say it is not available) once.
fn join_notes(reason: Option<String>, hint: Option<String>) -> Option<String> {
    match (reason, hint) {
        (Some(reason), Some(hint)) => {
            let key = |s: &str| s.trim().trim_end_matches('.').to_lowercase();
            Some(if key(&reason) == key(&hint) { reason } else { format!("{reason} {hint}") })
        }
        (reason, hint) => reason.or(hint),
    }
}

impl<E: Engine, S: SettingsStore, L: LoginItem> AppCore<E, S, L> {
    pub fn new(engine: E, store: S, login: L) -> Self {
        let settings = store.load().sanitized();
        Self {
            engine,
            store,
            login,
            settings,
            devices: None,
            last_datagrams: None,
            packets_per_second: 0.0,
            media_note: None,
            selection_seen: None,
            save_error: None,
            bt_idle_error: None,
            artwork: None,
        }
    }

    pub fn engine(&self) -> &E {
        &self.engine
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Writes the settings. A failure does not undo the change, which is
    /// in use anyway (the engine gets it): the window shows why on its
    /// error line ([`UiState::save_error`]) until a write succeeds.
    fn save(&mut self) {
        self.save_error = self
            .store
            .save(&self.settings)
            .err()
            .map(|e| format!("The settings could not be saved ({e}); the change lasts until the app quits."));
    }

    fn quality(&self) -> StreamQuality {
        self.settings.quality().unwrap_or_default()
    }

    fn latency(&self) -> JitterLatencyMode {
        parse_latency(&self.settings.latency).unwrap_or(JitterLatencyMode::Balanced)
    }

    fn sending(&mut self) -> bool {
        self.engine.sender_running()
    }

    fn receiving(&mut self) -> bool {
        self.engine.receiver_running()
    }

    // MARK: - State

    /// Whether the sender and the receiver are running, as `(sending,
    /// receiving)`. Cheap: no discovery, no device scan, no rate bookkeeping
    /// (the tray polls this while the window may never open).
    pub fn activity(&mut self) -> (bool, bool) {
        (self.engine.sender_running(), self.engine.receiver_running())
    }

    pub fn state(&mut self) -> UiState {
        let snapshot = self.engine.sender_snapshot();
        if let Some(snapshot) = &snapshot {
            self.follow_selection(&snapshot.selection);
        }
        let sender = self.sender_view(snapshot.as_ref());
        let internet = self.internet_view(snapshot.as_ref());
        let media = self.media_view(snapshot.as_ref());
        let receiver = self.receiver_view();
        let bluetooth_idle = self.bt_idle_view();
        UiState {
            sender,
            internet,
            media,
            bluetooth_idle,
            receiver,
            settings: self.settings.clone(),
            capture_devices: self.devices(),
            qualities: quality_choices(),
            latencies: latency_choices(),
            save_error: self.save_error.clone(),
        }
    }

    fn devices(&mut self) -> Vec<CaptureDevice> {
        if self.devices.is_none() {
            self.devices = Some(self.engine.capture_devices());
        }
        self.devices.clone().unwrap_or_default()
    }

    /// Enumerates the capture devices again (window opened, refresh asked,
    /// or a start that names a device). The media note is asked again too:
    /// the adapter may have been installed while the app ran.
    pub fn refresh_devices(&mut self) -> CommandResult {
        self.devices = Some(self.engine.capture_devices());
        self.media_note = None;
        Ok(self.state())
    }

    /// The settings follow the running sender's receiver choice, so the
    /// window, a restart and the next launch agree with it (the Swift
    /// sender saves a phone's Connect as its pick the same way):
    /// - a receiver picked in the engine (a phone's Connect) becomes the
    ///   saved "Stream to" pick and ends the manual address, which the
    ///   engine dropped for it;
    /// - automatic (a phone's Connect that named no receiver, which Swift
    ///   saves as automatic too) clears the pick and ends the manual
    ///   address; an empty name is never saved as a pick;
    /// - a chosen host (only this app chooses one) keeps the saved
    ///   receiver for later.
    ///
    /// Only a new generation counts, and only once this app's own picks
    /// are applied: a pending selection is from before them, and they
    /// replace it. No clock is involved, so a control loop that stalls
    /// (phones that stopped reading) cannot turn a stale selection into a
    /// save.
    fn follow_selection(&mut self, selection: &SenderSelection) {
        if self.adopt_selection(selection) {
            self.save();
        }
    }

    /// [`Self::follow_selection`] without the write; true when the
    /// settings changed.
    fn adopt_selection(&mut self, selection: &SenderSelection) -> bool {
        if selection.pending || self.selection_seen == Some(selection.generation) {
            return false;
        }
        self.selection_seen = Some(selection.generation);
        if selection.host.is_some() {
            return false;
        }
        let receiver = name(selection.receiver.clone());
        let changed = self.settings.receiver != receiver || self.settings.use_manual_address;
        self.settings.receiver = receiver;
        self.settings.use_manual_address = false;
        changed
    }

    /// Stops a running sender; the settings take its final selection (a
    /// phone's Connect or a pick just before the stop is in it), unsaved:
    /// true when they changed, so the caller writes them once.
    fn stop_sender(&mut self) -> bool {
        let changed = self.engine.stop_sender().is_some_and(|selection| self.adopt_selection(&selection));
        self.selection_seen = None;
        changed
    }

    fn sender_view(&mut self, snapshot: Option<&SenderSnapshot>) -> SenderView {
        let selected_receiver = self.settings.receiver.clone();
        let Some(snapshot) = snapshot else {
            self.last_datagrams = None;
            self.packets_per_second = 0.0;
            return SenderView {
                device: self.effective_device().unwrap_or_else(|| "Default input".into()),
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

    fn internet_view(&mut self, snapshot: Option<&SenderSnapshot>) -> InternetView {
        // A running sender's own poll is the fresher answer; the window's
        // monitor covers the rest.
        let sender_state = snapshot
            .map(|s| s.status.tailscale.clone())
            .filter(|t| !matches!(t, TailscaleState::Unknown | TailscaleState::ProbeFailed));
        let state = sender_state.unwrap_or_else(|| self.engine.tailscale());
        let (tailscale, tailscale_label) = tailscale_view(&state);
        let status = snapshot.map(|s| &s.status).filter(|s| s.streaming_to.is_some());
        let manual_in_use = status.is_some_and(|s| s.host_target);
        let path = status.and_then(|s| s.path).map(|p| path_view(p, manual_in_use));
        InternetView {
            tailscale: tailscale.to_owned(),
            tailscale_label,
            path: path.as_ref().map(|(kind, _)| (*kind).to_owned()),
            path_label: path.map(|(_, label)| label),
            manual_in_use,
            manual_address: self.settings.manual_address.clone(),
            use_manual_address: self.settings.use_manual_address,
            peers: peer_views(self.engine.tailscale_status().as_ref()),
        }
    }

    fn media_view(&mut self, snapshot: Option<&SenderSnapshot>) -> MediaView {
        let enabled = self.settings.media_control;
        let Some(snapshot) = snapshot else {
            self.artwork = None;
            let note = if enabled {
                self.media_note.get_or_insert_with(|| self.engine.media_note()).clone()
            } else {
                Some("Off: the phone's play / pause mutes this Mac instead.".into())
            };
            return MediaView { enabled, note, ..MediaView::default() };
        };
        let Some(media) = &snapshot.status.media else {
            self.artwork = None;
            let note = if enabled {
                // Asked for but not available (another platform, or the
                // system refused): the engine's own reason, then how to
                // get the adapter if it is missing.
                let hint = self.media_note.get_or_insert_with(|| self.engine.media_note()).clone();
                join_notes(snapshot.media_error.clone(), hint)
            } else {
                Some("Off: the phone's play / pause mutes this Mac instead.".into())
            }
            .or_else(|| Some("Media control is not available.".into()));
            return MediaView { enabled, forwarding: Some(false), note, ..MediaView::default() };
        };
        // The picture is not in the snapshot: only its key is. The bytes are
        // fetched once per key, and stored under the key of the bytes got
        // (the track may have changed since the snapshot).
        let mut shown_key = media.artwork_key.clone();
        if let Some(key) = &media.artwork_key {
            if self.artwork.as_ref().map_or(true, |(current, _)| current != key) {
                self.artwork = self.engine.sender_artwork().map(|bytes| (artwork_key(&bytes), bytes.to_vec()));
                shown_key = self.artwork.as_ref().map(|(current, _)| current.clone());
            }
        }
        let now_playing = media.now_playing.as_ref().map(|info| {
            let artwork_key = shown_key.clone();
            NowPlayingView {
                title: info.title.clone(),
                artist: info.artist.clone().filter(|a| !a.is_empty()),
                app: info.app.clone().filter(|a| !a.is_empty()),
                playing: info.is_playing,
                artwork_key,
            }
        });
        if now_playing.as_ref().map_or(true, |n| n.artwork_key.is_none()) {
            self.artwork = None;
        }
        let note = media.problem.clone().or_else(|| {
            (!media.can_control).then(|| "This Mac's player cannot be controlled now: the phone's play / pause mutes instead.".into())
        });
        MediaView { enabled, forwarding: Some(media.can_control), note, now_playing }
    }

    /// The Now Playing artwork as a `data:` URL, if `key` is still the
    /// current one.
    pub fn artwork(&self, key: &str) -> Option<String> {
        self.artwork.as_ref().filter(|(current, _)| current == key).map(|(_, bytes)| jpeg_data_url(bytes))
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

    /// The device the sender captures: the saved choice; else, unless the
    /// user chose "Default input", the Mac Audio Bridge loopback when it
    /// exists (the webcam microphone would send the phone silence); else
    /// `None` (the default input).
    fn effective_device(&mut self) -> Option<String> {
        if self.settings.sender_device.is_some() || self.settings.sender_default_input {
            return self.settings.sender_device.clone();
        }
        self.devices().into_iter().find(|d| d.bridge && d.kind == DeviceKind::Output).map(|d| d.name)
    }

    fn sender_request(&mut self) -> SenderRequest {
        SenderRequest {
            device: self.effective_device(),
            quality: self.quality(),
            volume: self.settings.sender_volume,
            receiver: self.settings.receiver.clone(),
            host: self.settings.manual_target(),
            media_control: self.settings.media_control,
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
        // A restart keeps the session's mute (volume and quality are in the
        // settings) and the engine's receiver choice: its final selection
        // has a phone's Connect from just before the restart (one write
        // below saves it with the device).
        let muted = self.engine.sender_snapshot().is_some_and(|s| s.status.muted);
        if self.sending() {
            self.stop_sender();
        }
        self.save();
        self.last_datagrams = None;
        let request = self.sender_request();
        self.engine.start_sender(request)?;
        // The engine starts with the settings' choice: generation 0.
        self.selection_seen = Some(0);
        if muted {
            self.engine.sender_command(LocalCommand::SetMuted(true));
        }
        Ok(self.state())
    }

    pub fn stop_sending(&mut self) -> CommandResult {
        if self.stop_sender() {
            self.save();
        }
        Ok(self.state())
    }

    /// The capture device for the next start; restarts a running sender.
    pub fn set_capture_device(&mut self, device: Option<String>) -> CommandResult {
        // Choosing "Default input" (no name) is a choice too.
        self.settings.sender_default_input = name(device.clone()).is_none();
        if self.sending() {
            return self.start_sending(device);
        }
        self.settings.sender_device = name(device);
        self.save();
        Ok(self.state())
    }

    pub fn set_sender_volume(&mut self, value: f32) -> CommandResult {
        let value = volume(value)?;
        self.settings.sender_volume = value;
        self.save();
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
        self.save();
        if self.sending() {
            self.engine.sender_command(LocalCommand::SetQuality(quality));
        }
        Ok(self.state())
    }

    /// The receiver to stream to (`None`: automatic, the phone decides).
    /// A failed save still reaches a running sender (and shows the error).
    pub fn select_receiver(&mut self, receiver: Option<String>) -> CommandResult {
        let receiver = name(receiver);
        self.settings.receiver = receiver.clone();
        // A receiver pick ends the manual address (the engine's selection
        // drops a chosen host the same way).
        self.settings.use_manual_address = false;
        self.save();
        if self.sending() {
            self.engine.sender_command(LocalCommand::SelectReceiver(receiver));
        }
        Ok(self.state())
    }

    /// Streams to a typed address ("Manual address": an IP and an optional
    /// port) instead of any receiver; refused unless it parses.
    pub fn use_manual_address(&mut self, text: &str) -> CommandResult {
        let address = parse_manual_address(text)?;
        self.settings.manual_address = Some(address.to_string());
        self.settings.use_manual_address = true;
        self.save();
        if self.sending() {
            self.engine.sender_choose_host(Some(address));
        }
        Ok(self.state())
    }

    /// Back to the receivers on the network (the address stays saved).
    pub fn use_receivers(&mut self) -> CommandResult {
        let was_manual = self.settings.use_manual_address;
        self.settings.use_manual_address = false;
        self.save();
        if was_manual && self.sending() {
            self.engine.sender_choose_host(None);
            if let Some(receiver) = self.settings.receiver.clone() {
                self.engine.sender_command(LocalCommand::SelectReceiver(Some(receiver)));
            }
        }
        Ok(self.state())
    }

    /// Now Playing and the phone's media commands. The engine takes it at
    /// start, so a running sender restarts (keeping its mute), and the
    /// restart saves it; a restart refused while the sender runs on (its
    /// device is gone) keeps the value that sender has.
    pub fn set_media_control(&mut self, enabled: bool) -> CommandResult {
        let previous = std::mem::replace(&mut self.settings.media_control, enabled);
        if previous != enabled && self.sending() {
            let restarted = self.start_sending(self.settings.sender_device.clone());
            if restarted.is_err() && self.sending() {
                self.settings.media_control = previous;
            }
            return restarted;
        }
        self.save();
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
        self.save();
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
        self.save();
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
        self.save();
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
        self.save();
        Ok(self.state())
    }

    /// Stops both sides (quit); the settings follow the sender's final
    /// selection.
    pub fn shutdown(&mut self) {
        if self.stop_sender() {
            self.save();
        }
        self.engine.stop_receiver();
    }
}

mod bluetooth;

#[cfg(test)]
mod tests;
