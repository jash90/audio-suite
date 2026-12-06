//! The commands the window calls, as plain functions over an [`Engine`], a
//! [`SettingsStore`] and a [`LoginItem`]. The Tauri shell wraps each in a
//! `#[tauri::command]`; tests call them directly with fakes.
//!
//! Nothing starts on its own, with one exception: the sender and the
//! receiver run only after the user starts them, and the login item
//! changes only when toggled. The exception is automatic mode (macOS with
//! the audio driver, [`Settings::follow_output`], on by default like the
//! Swift sender): [`AppCore::launch`] starts the sender at app launch, so
//! phones see this Mac and can switch its output; it streams only while
//! the Mac's default output is "iPhone (Mac Audio Bridge)".

use bridge_core::JitterLatencyMode;
use bridge_engine::sender_control::LocalCommand;
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_service::SenderSelection;
use bridge_engine::sender_output::BRIDGE_OUTPUT_NAME;
use bridge_proto::media::MediaCommand;
use bridge_proto::quality::{InternetQuality, StreamQuality};

use crate::engine::{BridgeOutput, Engine, OutputAction, ReceiverRequest, SenderRequest, SenderSnapshot};
use crate::model::{
    artwork_key, internet_quality_choices, jpeg_data_url, latency_choices, parse_latency, path_view, profile_note,
    quality_choices, rate, tailscale_view,
    FollowView, InternetView, MediaView, NowPlayingView, ReceiverView, SenderView, SystemSoundView, UiState,
};
use crate::model::{CaptureDevice, DeviceKind};
use crate::peers::{looks_like_name, peer_views, resolve_tailnet_name};
use crate::permissions::{local_network_denied, local_network_view, recording_view, refused_hint, PermissionView, RecordingCheck};
use crate::settings::{parse_manual_address, Settings, SettingsStore};

mod mic;

pub use mic::{mic_level_view, mic_view, MicLevelView, MicView};

/// "Launch at login" (the Tauri autostart plugin in the app).
pub trait LoginItem: Send {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String>;

    /// Whether the system has this app's login item, when the item can
    /// tell. `None` (the default) shows the saved setting instead.
    fn is_enabled(&self) -> Option<bool> {
        None
    }

    /// The item is registered but macOS waits for the user to allow it
    /// (System Settings > General > Login Items).
    fn needs_approval(&self) -> bool {
        false
    }

    /// Opens System Settings > General > Login Items.
    fn open_settings(&self) -> Result<(), String> {
        Err("Login Items settings cannot be opened from here.".into())
    }
}

/// A frame count that has not moved for this long reads as no capture.
const TAP_STALE_SECONDS: f64 = 2.5;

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
    last_frames: Option<(u64, f64)>,
    frames_per_second: f64,
    /// [`Engine::media_note`], asked again when the window opens
    /// ([`AppCore::refresh_devices`]), not on every poll.
    media_note: Option<Option<String>>,
    /// The [`SenderSelection::generation`] the settings follow (`None`:
    /// no sender running).
    selection_seen: Option<u64>,
    /// The running sender's Internet quality at the last poll (`None`: no
    /// sender polled yet).
    internet_quality_seen: Option<InternetQuality>,
    /// Why the last settings write failed (`None`: it succeeded).
    save_error: Option<String>,
    /// Why the Bluetooth idle listener could not start at launch.
    bt_idle_error: Option<String>,
    /// The Now Playing artwork last shown: its key and the JPEG.
    artwork: Option<(String, Vec<u8>)>,
    /// The running sender is the automatic-mode one.
    follow_running: bool,
    /// The bridge output as last looked up (`None`: not yet).
    bridge: Option<BridgeOutput>,
    /// Why the last automatic start failed; not retried until the bridge
    /// output or the setting changes.
    follow_error: Option<String>,
    /// The last sender start failed because Local Network access is off.
    local_network_denied: bool,
    /// The System Audio Recording check of the current stream.
    recording: RecordingCheck,
    /// What the login item reported at start and after each change; it
    /// overrides the saved `launch_at_login` on screen. The setting is
    /// shared with the Tauri app, whose own login item can differ.
    login_enabled: Option<bool>,
    /// The login item waits for the user's approval ([`LoginItem::needs_approval`]),
    /// read with `login_enabled`.
    login_needs_approval: bool,
    /// The system default input at the last state: a change restarts a
    /// sender that captures the default input, which otherwise keeps the
    /// device it opened.
    system_input_seen: Option<String>,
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
        crate::diagnostics::set_verbose(settings.diagnostic_logs);
        let login_enabled = login.is_enabled();
        let login_needs_approval = login.needs_approval();
        Self {
            engine,
            store,
            login,
            settings,
            devices: None,
            last_datagrams: None,
            packets_per_second: 0.0,
            last_frames: None,
            frames_per_second: 0.0,
            media_note: None,
            selection_seen: None,
            internet_quality_seen: None,
            save_error: None,
            bt_idle_error: None,
            artwork: None,
            follow_running: false,
            bridge: None,
            follow_error: None,
            local_network_denied: false,
            recording: RecordingCheck::default(),
            login_enabled,
            login_needs_approval,
            system_input_seen: None,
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

    /// The phone mic's level meter (no snapshot built: polled ~10 × per
    /// second while mic audio arrives).
    pub fn mic_level(&mut self) -> MicLevelView {
        mic_level_view(self.engine.sender_mic_level())
    }

    /// `[left, right]` output peaks since the last call (0...1), for a
    /// level meter. No snapshot built: a meter polls it several times a
    /// second while the window shows it.
    pub fn send_level(&mut self) -> [f32; 2] {
        self.engine.sender_send_level()
    }

    /// Whether the sender and the receiver are running, as `(sending,
    /// receiving)`. Cheap: no discovery, no device scan, no rate bookkeeping
    /// (the tray polls this while the window may never open).
    /// In automatic mode the sender runs all the time: "sending" is
    /// streaming then.
    /// A lost automatic sender is restarted from here too: the window is
    /// usually closed.
    pub fn activity(&mut self) -> (bool, bool) {
        if self.follow_running && !self.engine.sender_running() {
            self.ensure_follow();
        }
        let sending = if self.follow_running { self.engine.sender_streaming() } else { self.engine.sender_running() };
        (sending, self.engine.receiver_running())
    }

    pub fn state(&mut self) -> UiState {
        self.ensure_follow();
        // Read on every state (the window's poll; the closed window reads
        // only `activity`): the user may allow or remove the item in System
        // Settings while the window is open or just opened.
        self.read_login_item();
        let system_sound = self.engine.system_sound();
        self.follow_system_input(system_sound.as_ref());
        let snapshot = self.engine.sender_snapshot();
        if let Some(snapshot) = &snapshot {
            self.follow_selection(&snapshot.selection);
            let output = self.adopt_output(snapshot);
            let quality = self.adopt_internet_quality(snapshot);
            if self.adopt_book(snapshot) || output || quality {
                self.save();
            }
        }
        let sender = self.sender_view(snapshot.as_ref());
        let internet = self.internet_view(snapshot.as_ref());
        let media = self.media_view(snapshot.as_ref());
        let mic = mic_view(snapshot.as_ref().and_then(|s| s.mic.as_ref()));
        let receiver = self.receiver_view();
        let bluetooth_idle = self.bt_idle_view();
        UiState {
            sender,
            internet,
            media,
            bluetooth_idle,
            mic,
            receiver,
            settings: Settings { launch_at_login: self.login_enabled.unwrap_or(self.settings.launch_at_login), ..self.settings.clone() },
            capture_devices: self.devices(),
            system_sound,
            qualities: quality_choices(),
            latencies: latency_choices(),
            save_error: self.save_error.clone(),
            login_needs_approval: self.login_needs_approval,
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
    /// phone's Connect or a pick just before the stop is in it) and its
    /// remembered output, unsaved: true when they changed, so the caller
    /// writes them once.
    fn stop_sender(&mut self) -> bool {
        let last = if self.engine.sender_running() { self.engine.sender_snapshot() } else { None };
        let output = self.follow_running && last.as_ref().is_some_and(|s| self.adopt_output(s));
        let book = last.as_ref().is_some_and(|s| self.adopt_book(s));
        let quality = last.as_ref().is_some_and(|s| self.adopt_internet_quality(s));
        let changed = self.engine.stop_sender().is_some_and(|selection| self.adopt_selection(&selection));
        self.selection_seen = None;
        self.internet_quality_seen = None;
        self.follow_running = false;
        changed || output || book || quality
    }

    /// An Internet quality a phone picked goes to the settings, so the next
    /// start keeps it. Only a change in the sender counts: a pick made here
    /// is saved at once and may reach the sender a poll later. True when
    /// the settings changed.
    fn adopt_internet_quality(&mut self, snapshot: &SenderSnapshot) -> bool {
        let now = snapshot.status.internet_quality;
        let before = self.internet_quality_seen.replace(now);
        if before.is_none_or(|b| b == now) || self.settings.internet_quality() == now {
            return false;
        }
        self.settings.internet_quality = now.raw_value().to_owned();
        true
    }

    /// The tailnet address book the sender learnt goes to the settings, so
    /// the next start has it (Swift keeps `tailnetBook` in UserDefaults).
    /// True when the settings changed.
    fn adopt_book(&mut self, snapshot: &SenderSnapshot) -> bool {
        let book = &snapshot.status.tailnet_book;
        if book.is_empty() || *book == self.settings.tailnet_book {
            return false;
        }
        self.settings.tailnet_book = book.clone();
        true
    }

    /// The automatic-mode sender's remembered output (what "Switch back"
    /// restores) goes to the settings, so the next launch has it (Swift
    /// saves it to UserDefaults on every change; here when the window
    /// polls and at a stop). True when the settings changed.
    fn adopt_output(&mut self, snapshot: &SenderSnapshot) -> bool {
        let Some(remembered) = snapshot.status.output.as_ref().and_then(|o| o.remembered.as_ref()) else { return false };
        self.settings.set_remembered_output(Some(remembered))
    }

    // MARK: - Automatic mode

    fn bridge_output(&mut self) -> BridgeOutput {
        let bridge = self.engine.bridge_output();
        if self.bridge != Some(bridge) {
            // A driver installed or removed: a failed start may work now.
            self.bridge = Some(bridge);
            self.follow_error = None;
        }
        bridge
    }

    /// Starts the automatic-mode sender at app launch (the Tauri shell
    /// calls this once, right after creating the core).
    pub fn launch(&mut self) {
        self.ensure_follow();
    }

    /// Automatic mode runs when it is on and the driver is there: a manual
    /// sender gives way to it; turned off, it stops. A driver that goes
    /// away while it runs (coreaudiod restarting after an install) does
    /// not stop it: the sender waits for the output to come back.
    fn ensure_follow(&mut self) {
        // Looked up even when off: the window shows the toggle only where
        // it applies.
        let bridge = self.bridge_output();
        if !self.settings.follow_output {
            if self.follow_running && self.stop_sender() {
                self.save();
            }
            return;
        }
        // The engine lost the automatic sender (a capture rebuild that
        // failed to restart it): start it again, once; a failure is shown.
        if self.follow_running && !self.engine.sender_running() {
            self.follow_running = false;
        }
        if self.follow_running || bridge != BridgeOutput::Present || self.follow_error.is_some() {
            return;
        }
        let mut changed = false;
        if self.sending() {
            changed = self.stop_sender();
        }
        match self.engine.start_sender(self.follow_request()) {
            Ok(()) => {
                self.local_network_denied = false;
                self.follow_running = true;
                self.last_datagrams = None;
                self.last_frames = None;
                // The engine starts with the settings' choice: generation 0.
                self.selection_seen = Some(0);
            }
            Err(error) => {
                self.local_network_denied = local_network_denied(&error);
                self.follow_error = Some(error);
            }
        }
        if changed {
            self.save();
        }
    }

    /// Automatic mode captures the bridge output itself, so the request
    /// names no device (and skips the device lookup of [`Self::sender_request`]).
    fn follow_request(&self) -> SenderRequest {
        SenderRequest {
            follow_output: true,
            remembered_output: self.settings.remembered_output(),
            ..self.request_with_device(None)
        }
    }

    /// "Stream when the Mac's output is iPhone (Mac Audio Bridge)".
    /// Turned off while the bridge is the Mac's output, the output switches
    /// back first (as the tray's Stop does): nothing would capture the
    /// bridge any more and the Mac would go silent.
    pub fn set_follow_output(&mut self, enabled: bool) -> CommandResult {
        if !enabled && self.follow_running && self.output_is_ours() {
            self.engine.sender_output_action(OutputAction::SwitchBack);
        }
        self.settings.follow_output = enabled;
        self.follow_error = None;
        self.save();
        self.ensure_follow();
        Ok(self.state())
    }

    fn output_is_ours(&mut self) -> bool {
        self.engine.sender_snapshot().is_some_and(|s| s.status.output.as_ref().is_some_and(|o| o.output_is_ours))
    }

    fn output_action(&mut self, action: OutputAction) -> CommandResult {
        if !self.follow_running {
            return Err("Automatic streaming is off: pick what to send and Start instead.".into());
        }
        self.engine.sender_output_action(action);
        Ok(self.state())
    }

    /// "Use iPhone as output": the Mac's output becomes the bridge (the
    /// current one is remembered) and the phone streamed to is claimed.
    pub fn use_iphone_output(&mut self) -> CommandResult {
        self.output_action(OutputAction::UseBridge)
    }

    /// "Switch back to …": the remembered output (else the built-in one,
    /// else any other) becomes the Mac's output, which stops the stream.
    pub fn switch_back_output(&mut self) -> CommandResult {
        self.output_action(OutputAction::SwitchBack)
    }

    /// "Resume streaming to iPhone" after a phone's release left the
    /// output on the bridge.
    pub fn resume_streaming(&mut self) -> CommandResult {
        self.output_action(OutputAction::Resume)
    }

    /// The tray menu's "Stop Sending and Receiving": the receiver stops;
    /// a manual sender stops; in automatic mode the Mac's output switches
    /// back, which stops the stream (the sender keeps waiting, as the
    /// Swift sender does).
    pub fn stop_all(&mut self) {
        if self.follow_running {
            if self.engine.sender_streaming() {
                self.engine.sender_output_action(OutputAction::SwitchBack);
            }
        } else if self.stop_sender() {
            self.save();
        }
        self.engine.stop_receiver();
    }

    fn follow_view(&self, snapshot: Option<&SenderSnapshot>) -> Option<FollowView> {
        if !self.follow_running {
            return None;
        }
        let status = &snapshot?.status;
        // No output side yet: the service is starting, not missing a driver.
        let starting = status.output.is_none();
        let output = status.output.clone().unwrap_or_default();
        Some(FollowView {
            driver_installed: starting || output.driver_installed,
            output_is_ours: output.output_is_ours,
            output_name: output.default_output_name,
            previous_output: output.remembered.map(|d| d.name),
            released: status.released,
            used_by: status.used_by.clone(),
            problem: output.problem,
        })
    }

    fn follow_note(&self) -> Option<String> {
        if !self.settings.follow_output || self.follow_running {
            return None;
        }
        match (self.bridge, &self.follow_error) {
            (Some(BridgeOutput::Missing), _) => Some(
                "Automatic streaming needs the audio driver (install it above). Until then, pick what to send and Start."
                    .into(),
            ),
            (Some(BridgeOutput::Present), Some(error)) => {
                Some(format!("Automatic streaming could not start ({error}). Pick what to send and Start, or turn it off and on again."))
            }
            _ => None,
        }
    }

    fn sender_view(&mut self, snapshot: Option<&SenderSnapshot>) -> SenderView {
        let follow_supported = self.bridge.is_some_and(|b| b != BridgeOutput::Unsupported);
        let (follow, follow_note) = (self.follow_view(snapshot), self.follow_note());
        let permission = self.permission(snapshot);
        let view = self.sender_view_base(snapshot);
        SenderView { follow_supported, follow, follow_note, permission, ..view }
    }

    /// A privacy permission in the way (see [`crate::permissions`]): Local
    /// Network after a start refused by it, System Audio Recording while a
    /// stream of the bridge hears only silence though an app plays to it.
    fn permission(&mut self, snapshot: Option<&SenderSnapshot>) -> Option<PermissionView> {
        let run = snapshot.is_some_and(|s| {
            s.status.streaming_to.is_some() && (self.follow_running || s.device_label == BRIDGE_OUTPUT_NAME)
        });
        let audible = snapshot.is_some_and(|s| s.status.audio_playing);
        let now = snapshot.map_or(0.0, |s| s.at);
        let engine = &mut self.engine;
        if self.recording.update(run, audible, now, || engine.bridge_output_playing()) {
            return Some(recording_view());
        }
        (self.local_network_denied && snapshot.is_none()).then(local_network_view)
    }

    fn sender_view_base(&mut self, snapshot: Option<&SenderSnapshot>) -> SenderView {
        let selected_receiver = self.settings.receiver.clone();
        let Some(snapshot) = snapshot else {
            self.last_datagrams = None;
            self.packets_per_second = 0.0;
            self.last_frames = None;
            self.frames_per_second = 0.0;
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
        // The capture tap's rate, the same way (frames the tap delivered).
        let frames = (status.frames, snapshot.at);
        if !matches!(self.last_frames, Some((count, _)) if count == frames.0) {
            if self.last_frames.is_some() {
                self.frames_per_second = rate(self.last_frames, frames);
            }
            self.last_frames = Some(frames);
        }
        // A counter that stopped (the capture closed, or failed) is not a
        // rate: the status refreshes every second, so a count that has not
        // moved for a few seconds means nothing is captured.
        if self.last_frames.is_some_and(|(_, at)| snapshot.at - at > TAP_STALE_SECONDS) {
            self.frames_per_second = 0.0;
        }
        let warning = if snapshot.capture_failed && self.follow_running {
            // Each stream has its own counters: the next one clears it.
            Some("The audio capture stopped; switch the output away from iPhone and back.".to_owned())
        } else if snapshot.capture_failed {
            Some("The capture device stopped; stop and start sending again.".to_owned())
        } else if snapshot.other_sender {
            Some("Another sender (suite send or Mac Audio Bridge) runs on this Mac; stop one of them.".to_owned())
        } else if status.send_errors > 0 {
            let hint = refused_hint(status.endpoint.map(|e| e.ip()));
            Some(format!("{} datagrams were refused by the network.{hint}", status.send_errors))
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
            tap_frames_per_second: self.frames_per_second,
            kilobytes_per_second: status.megabytes_per_hour / 3.6,
            session_megabytes: status.session_bytes as f64 / 1e6,
            megabytes_per_hour: status.megabytes_per_hour,
            warning,
            ..SenderView::default()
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
            internet_quality: snapshot
                .map_or_else(|| self.settings.internet_quality(), |s| s.status.internet_quality)
                .raw_value()
                .to_owned(),
            internet_qualities: internet_quality_choices(),
            profile_note: status.map(|s| profile_note(s.profile, s.quality, s.internet_quality)),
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
            if self.artwork.as_ref().is_none_or(|(current, _)| current != key) {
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
        if now_playing.as_ref().is_none_or(|n| n.artwork_key.is_none()) {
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
        self.artwork_bytes(key).map(jpeg_data_url)
    }

    /// The Now Playing artwork (JPEG bytes) for a native window, if `key`
    /// is still the current one.
    pub fn artwork_bytes(&self, key: &str) -> Option<&[u8]> {
        self.artwork.as_ref().filter(|(current, _)| current == key).map(|(_, bytes)| bytes.as_slice())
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
        let device = self.effective_device();
        self.request_with_device(device)
    }

    fn request_with_device(&self, device: Option<String>) -> SenderRequest {
        SenderRequest {
            device,
            quality: self.quality(),
            volume: self.settings.sender_volume,
            receiver: self.settings.receiver.clone(),
            host: self.settings.manual_target(),
            media_control: self.settings.media_control,
            stats_log: self.settings.stats_log,
            follow_output: false,
            remembered_output: None,
            internet_quality: self.settings.internet_quality(),
            tailnet_book: self.settings.tailnet_book.clone(),
        }
    }

    /// Refuses the manual sender commands while automatic mode runs.
    fn manual_only(&self) -> Result<(), String> {
        if self.follow_running {
            Err("Automatic streaming is on: it streams while the Mac's output is iPhone (Mac Audio Bridge). Turn it off to pick a device and Start.".into())
        } else {
            Ok(())
        }
    }

    /// Starts streaming this computer's audio (a running sender restarts
    /// with the new device).
    pub fn start_sending(&mut self, device: Option<String>) -> CommandResult {
        self.manual_only()?;
        let device = name(device);
        self.check_device(device.as_deref())?;
        self.settings.sender_device = device;
        // A restart keeps the session's mute (volume and quality are in the
        // settings) and the engine's receiver choice: its final selection
        // has a phone's Connect from just before the restart (one write
        // below saves it with the device).
        self.restart_sender()?;
        Ok(self.state())
    }

    /// (Re)starts the manual sender with the settings' device.
    fn restart_sender(&mut self) -> Result<(), String> {
        let muted = self.engine.sender_snapshot().is_some_and(|s| s.status.muted);
        if self.sending() {
            self.stop_sender();
        }
        self.save();
        self.last_datagrams = None;
        self.last_frames = None;
        let request = self.sender_request();
        if let Err(error) = self.engine.start_sender(request) {
            self.local_network_denied = local_network_denied(&error);
            return Err(error);
        }
        self.local_network_denied = false;
        // The engine starts with the settings' choice: generation 0.
        self.selection_seen = Some(0);
        if muted {
            self.engine.sender_command(LocalCommand::SetMuted(true));
        }
        Ok(())
    }

    // MARK: - This Mac's output and input

    /// Makes `uid` the system default input (`input`) or output, as
    /// System Settings > Sound does. Automatic mode sees an output change
    /// as it sees one made in the Sound menu (picking iPhone (Mac Audio
    /// Bridge) streams, picking another output is a switch back); a sender
    /// that captures the default input moves to the new one at the next
    /// state.
    pub fn set_system_device(&mut self, input: bool, uid: String) -> CommandResult {
        self.engine.set_system_device(input, &uid)?;
        Ok(self.state())
    }

    /// The default output's volume, as the volume keys set it (on iPhone
    /// (Mac Audio Bridge) that is the stream's volume, as with the keys).
    pub fn set_system_volume(&mut self, value: f32) -> CommandResult {
        let value = volume(value)?;
        self.engine.set_system_volume(value)?;
        Ok(self.state())
    }

    /// A manual sender that captures the default input restarts when the
    /// default input changes (here or in System Settings).
    fn follow_system_input(&mut self, sound: Option<&SystemSoundView>) {
        let Some(current) = sound.and_then(|s| s.input.clone()) else { return };
        let Some(seen) = self.system_input_seen.replace(current.clone()) else { return };
        if seen == current || self.follow_running || !self.sending() || self.effective_device().is_some() {
            return;
        }
        // A failed start leaves the window on "Not sending", as a stop
        // would; Start shows the error.
        let _ = self.restart_sender();
    }

    pub fn stop_sending(&mut self) -> CommandResult {
        self.manual_only()?;
        if self.stop_sender() {
            self.save();
        }
        Ok(self.state())
    }

    /// A named device that is gone is an error, never a silent fall back to
    /// the default input (the microphone); the saved pick stays.
    fn check_device(&mut self, device: Option<&str>) -> Result<(), String> {
        let Some(wanted) = device else { return Ok(()) };
        self.devices = Some(self.engine.capture_devices());
        if self.devices().iter().any(|d| d.name == wanted) {
            Ok(())
        } else {
            Err(format!("The capture device \"{wanted}\" is not available; connect it or pick another."))
        }
    }

    /// The capture device for the next start; restarts a running sender.
    /// In automatic mode, picking anything but the bridge (which automatic
    /// mode captures already) is asking to send from it: automatic mode
    /// gives way and the pick streams at once (the toggle turns it back on).
    pub fn set_capture_device(&mut self, device: Option<String>) -> CommandResult {
        let picked = name(device.clone());
        if self.follow_running && picked.as_deref() != Some(BRIDGE_OUTPUT_NAME) {
            self.check_device(picked.as_deref())?;
            self.settings.sender_default_input = picked.is_none();
            self.set_follow_output(false)?;
            return self.start_sending(picked);
        }
        // Choosing "Default input" (no name) is a choice too.
        self.settings.sender_default_input = picked.is_none();
        if self.sending() && !self.follow_running {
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

    /// The Internet profile's Opus rung (the phone has the same picker):
    /// saved, and sent to a running sender.
    pub fn set_internet_quality(&mut self, raw: &str) -> CommandResult {
        let quality = InternetQuality::from_raw_value(raw).ok_or_else(|| format!("unknown Internet quality \"{raw}\""))?;
        self.settings.internet_quality = quality.raw_value().to_owned();
        self.save();
        if self.sending() {
            self.engine.sender_command(LocalCommand::SetInternetQuality(quality));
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
        let address = match parse_manual_address(text) {
            Ok(address) => address,
            Err(error) => {
                let peers = peer_views(self.engine.tailscale_status().as_ref());
                match resolve_tailnet_name(text, &peers) {
                    Some(resolved) => resolved?,
                    None if looks_like_name(text) => {
                        return Err(format!(
                            "\"{}\" is no device on your tailnet; type its IP address or its Tailscale name.",
                            text.trim()
                        ))
                    }
                    None => return Err(error),
                }
            }
        };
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

    /// Previous, play / pause or next for this Mac's player (the Now
    /// Playing card's buttons): the same media system the phone's commands
    /// reach, through the running sender, whether or not it streams.
    pub fn media_command(&mut self, command: MediaCommand) -> CommandResult {
        if !self.settings.media_control {
            return Err("Media control is off: turn on \"The phone controls this Mac's player\".".into());
        }
        if !self.sending() {
            return Err("Nothing to control: Now Playing shows while the sender runs.".into());
        }
        self.engine.sender_media(command);
        Ok(self.state())
    }

    /// Now Playing and the phone's media commands. The engine takes it at
    /// start, so a running sender restarts (keeping its mute), and the
    /// restart saves it; a restart refused while the sender runs on (its
    /// device is gone) keeps the value that sender has.
    pub fn set_media_control(&mut self, enabled: bool) -> CommandResult {
        let previous = std::mem::replace(&mut self.settings.media_control, enabled);
        if previous != enabled && self.follow_running {
            // The automatic sender restarts with it (saved first, so a
            // failed restart keeps the choice for the next one).
            self.save();
            if self.stop_sender() {
                self.save();
            }
            self.follow_error = None;
            self.ensure_follow();
            return Ok(self.state());
        }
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

    /// "Write a stats log": the sender reads it at its start, so a running
    /// sender keeps its files until the next start (no restart, no gap in
    /// the audio for a diagnostics switch).
    pub fn set_stats_log(&mut self, enabled: bool) -> CommandResult {
        self.settings.stats_log = enabled;
        self.save();
        Ok(self.state())
    }

    /// "Detailed logs" in Settings: the log file gets this suite's info and
    /// debug records from now on.
    pub fn set_diagnostic_logs(&mut self, enabled: bool) -> CommandResult {
        self.settings.diagnostic_logs = enabled;
        crate::diagnostics::set_verbose(enabled);
        self.save();
        Ok(self.state())
    }

    /// The switches an exported log's `info.txt` names.
    pub fn diagnostic_info(&mut self) -> Vec<(String, String)> {
        let on = |b: bool| if b { "on" } else { "off" }.to_owned();
        let sending = self.sending();
        let receiving = self.receiving();
        let s = &self.settings;
        vec![
            ("Detailed logs".into(), on(s.diagnostic_logs)),
            ("Stats log".into(), on(s.stats_log)),
            ("Follow the output".into(), on(s.follow_output)),
            ("Disconnect idle Bluetooth headphones".into(), if s.bt_idle_enabled { format!("after {} min", s.bt_idle_minutes) } else { on(false) }),
            ("Streaming".into(), on(sending)),
            ("Listening".into(), on(receiving)),
        ]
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
        let result = self.login.set_enabled(enabled);
        self.read_login_item();
        // Registered but waiting for the user's allowance: not a failure.
        // The banner and the feed line say so, and the setting follows.
        if !(enabled && self.login_needs_approval) {
            result?;
        }
        self.settings.launch_at_login = enabled;
        self.save();
        Ok(self.state())
    }

    /// Opens System Settings > General > Login Items (to allow the login
    /// item macOS waits for).
    pub fn open_login_items(&mut self) -> CommandResult {
        self.login.open_settings()?;
        Ok(self.state())
    }

    fn read_login_item(&mut self) {
        self.login_enabled = self.login.is_enabled();
        self.login_needs_approval = self.login.needs_approval();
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
