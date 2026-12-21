//! The backend: `suite-desktop-core`'s [`AppCore`] and the audio driver
//! behind one object-safe interface, so the window layers never name the
//! engine type and the same UI runs on the live engine or the demo one.
//!
//! Every method may block (a sender start opens devices, a driver install
//! waits on the administrator prompt): the UI calls them off the main
//! thread only. The driver has its own lock, so an open password prompt
//! never holds up the state polls or Stop and Quit.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use suite_desktop_core::driver::{DriverManager, DriverView, Osascript};
use suite_desktop_core::updater::{UpdateView, Updater};
use suite_desktop_core::{AppCore, Engine, LoginItem, SettingsStore};

use crate::core::command::{Command, Target};
use crate::core::services::Services;
use crate::core::settings_area::PreferenceAction;
use crate::core::view_model::Snapshot;

/// The audio driver actions (the administrator prompt for install/remove).
pub trait DriverControl: Send + Sync {
    fn status(&self) -> DriverView;
    fn install(&self) -> Result<DriverView, String>;
    fn remove(&self) -> Result<DriverView, String>;
}

impl DriverControl for DriverManager<Osascript> {
    fn status(&self) -> DriverView {
        DriverManager::status(self)
    }
    fn install(&self) -> Result<DriverView, String> {
        DriverManager::install(self)
    }
    fn remove(&self) -> Result<DriverView, String> {
        DriverManager::remove(self)
    }
}

pub trait Backend: Send + Sync + 'static {
    /// The full state (window open).
    fn snapshot(&self) -> Snapshot;
    /// `(sending, receiving)`: cheap, for the tray while the window is closed.
    fn activity(&self) -> (bool, bool);
    /// Runs a [`Target::Backend`] command; returns the state after it.
    fn run(&self, command: &Command) -> Result<Snapshot, String>;
    /// Stops both sides and releases the services (quit).
    fn shutdown(&self);
    /// The phone mic's level in dBFS (−60 ..= 0) for the meter; cheap, read
    /// several times a second only while the meter shows.
    fn mic_level(&self) -> f32 {
        -60.0
    }
    /// The Now Playing artwork (JPEG) for `key`, while it is current.
    fn artwork(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }
    /// Read the existing mixer without a full device or peer refresh.
    fn app_activity(&self) -> Option<String> {
        None
    }
    /// The menu's Bluetooth idle line (`None`: no listener here). Cheap:
    /// polled with the activity while the window is closed.
    fn bt_idle_line(&self) -> Option<String> {
        None
    }
    /// `[left, right]` peaks of what was sent since the last call (0 ..= 1)
    /// for the output meters; cheap, read several times a second only while
    /// a look shows a meter.
    fn send_level(&self) -> [f32; 2] {
        [0.0; 2]
    }
}

pub struct CoreBackend<E, S, L> {
    core: Mutex<AppCore<E, S, L>>,
    driver: Box<dyn DriverControl>,
    /// One administrator prompt at a time.
    driver_lock: Mutex<()>,
    /// The last driver status (read again on refresh and after an action).
    driver_view: Mutex<DriverView>,
    /// Shut down (quitting): nothing may touch the core any more. A state
    /// read would start the automatic-mode sender again.
    closed: AtomicBool,
    /// The last state read, returned (stopped) to readers after shutdown.
    last: Mutex<Option<suite_desktop_core::model::UiState>>,
    /// Per-app audio and handoff, each under its own lock.
    services: Services,
    /// Updates of the app (`None`: the demo and the tests never look).
    updater: Option<Arc<Updater>>,
    /// "Export logs…" writes a ZIP to the Downloads folder: only the app
    /// does ([`Self::with_log_export`]); the demo and the tests never touch
    /// the user's files.
    log_export: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl<E: Engine + 'static, S: SettingsStore + 'static, L: LoginItem + 'static> CoreBackend<E, S, L> {
    pub fn new(core: AppCore<E, S, L>, driver: Box<dyn DriverControl>) -> Self {
        let driver_view = driver.status();
        Self {
            core: Mutex::new(core),
            driver,
            driver_lock: Mutex::new(()),
            driver_view: Mutex::new(driver_view),
            closed: AtomicBool::new(false),
            last: Mutex::new(None),
            services: Services::default(),
            updater: None,
            log_export: false,
        }
    }

    /// The app's backend: "Export logs…" writes to the Downloads folder.
    pub fn with_log_export(mut self) -> Self {
        self.log_export = true;
        self
    }

    /// The same backend checking for and installing updates.
    pub fn with_updater(mut self, updater: Updater) -> Self {
        self.updater = Some(Arc::new(updater));
        self
    }

    /// A check is due (at start, then daily): it runs on its own thread,
    /// and the next state read shows what it found.
    fn check_in_background(&self) {
        let Some(updater) = &self.updater else { return };
        if !updater.check_due() {
            return;
        }
        let updater = Arc::clone(updater);
        let started = std::thread::Builder::new().name("update-check".into()).spawn(move || {
            if let Err(error) = updater.check() {
                log::info!("update check: {error}");
            }
        });
        if let Err(error) = started {
            log::warn!("update check did not start: {error}");
        }
    }

    /// The same backend with per-app audio and handoff.
    pub fn with_services(mut self, services: Services) -> Self {
        self.services = services;
        self
    }

    fn with_state(&self, ui: suite_desktop_core::model::UiState) -> Snapshot {
        Snapshot {
            ui,
            driver: lock(&self.driver_view).clone(),
            apps: self.services.apps.view(),
            peers: self.services.handoff.view(),
            update: self.updater.as_ref().map(|u| u.view()).unwrap_or_else(|| UpdateView {
                current: env!("CARGO_PKG_VERSION").to_owned(),
                ..UpdateView::default()
            }),
        }
    }

    /// "Export logs…": a ZIP in the Downloads folder, shown in Finder.
    fn export_logs(&self) -> Result<(), String> {
        use suite_desktop_core::diagnostics::{self, ExportRequest};
        if !self.log_export {
            log::info!("logs not exported: a demo or test backend writes no files");
            return Ok(());
        }
        let mut info = vec![("App".to_owned(), format!("Audio Suite {}", env!("CARGO_PKG_VERSION")))];
        let driver = lock(&self.driver_view).clone();
        info.push(("Audio driver".into(), format!("{:?}, installed {}, bundled {}", driver.state, driver.installed.as_deref().unwrap_or("none"), driver.bundled.as_deref().unwrap_or("none"))));
        info.extend(lock(&self.core).diagnostic_info());
        let log_dir = diagnostics::installed_dir().map(Path::to_path_buf).or_else(diagnostics::default_dir).ok_or("no log folder")?;
        let out_dir = diagnostics::downloads_dir().ok_or("no Downloads folder")?;
        let request = ExportRequest { log_dir: &log_dir, extra_files: diagnostics::stats_files(), info, out_dir: &out_dir };
        let zip = diagnostics::export(&request)?;
        log::info!("logs exported to {}", zip.display());
        diagnostics::reveal_in_finder(&zip)
    }

    fn driver_action(&self, install: bool) -> Result<Snapshot, String> {
        let view = {
            let _guard = lock(&self.driver_lock);
            if install {
                self.driver.install()
            } else {
                self.driver.remove()
            }
        };
        // Read the status even after a failure: a cancelled prompt changed nothing.
        *lock(&self.driver_view) = view.unwrap_or_else(|_| self.driver.status());
        Ok(self.snapshot())
    }
}

impl<E, S, L> Backend for CoreBackend<E, S, L>
where
    E: Engine + 'static,
    S: SettingsStore + 'static,
    L: LoginItem + 'static,
{
    fn snapshot(&self) -> Snapshot {
        let mut core = lock(&self.core);
        if self.closed.load(Ordering::SeqCst) {
            let ui = lock(&self.last).clone().unwrap_or_else(|| Snapshot::empty().ui);
            return self.with_state(ui);
        }
        let ui = core.state();
        drop(core);
        *lock(&self.last) = Some(ui.clone());
        self.check_in_background();
        self.with_state(ui)
    }

    fn app_activity(&self) -> Option<String> {
        let apps = self.services.apps.view();
        apps.supported.then(|| crate::core::view_model::app_activity(&apps))
    }

    fn activity(&self) -> (bool, bool) {
        let mut core = lock(&self.core);
        if self.closed.load(Ordering::SeqCst) {
            return (false, false);
        }
        core.activity()
    }

    fn run(&self, command: &Command) -> Result<Snapshot, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("Audio Suite is quitting.".into());
        }
        if command.target() != Target::Backend {
            return Err(format!("\"{}\" is not a backend command", command.title()));
        }
        match command {
            // Their own locks: a pairing or a move must not hold up the core.
            Command::App(action) => {
                self.services.apps.run(action)?;
                return Ok(self.snapshot());
            }
            Command::Handoff(action) => {
                self.services.handoff.run(action)?;
                return Ok(self.snapshot());
            }
            // Outside the core lock: `log show` takes seconds.
            Command::Preference(PreferenceAction::ExportLogs) => {
                self.export_logs()?;
                return Ok(self.snapshot());
            }
            // The network and the tools, outside every other lock.
            Command::Preference(PreferenceAction::CheckForUpdates) => {
                let updater = self.updater.as_ref().ok_or("This build of Audio Suite does not update itself.")?;
                updater.check()?;
                return Ok(self.snapshot());
            }
            // On success the state says Restarting and the model quits; the
            // swap script waits for that.
            Command::Preference(PreferenceAction::InstallUpdate) => {
                let updater = self.updater.as_ref().ok_or("This build of Audio Suite does not update itself.")?;
                let version = updater.install(std::process::id())?;
                log::info!("update to {version} staged; quitting to install it");
                return Ok(self.snapshot());
            }
            Command::InstallDriver => return self.driver_action(true),
            Command::RemoveDriver => return self.driver_action(false),
            Command::RefreshDevices => {
                *lock(&self.driver_view) = self.driver.status();
            }
            _ => {}
        }
        let ui = {
            let mut core = lock(&self.core);
            if self.closed.load(Ordering::SeqCst) {
                return Err("Audio Suite is quitting.".into());
            }
            match command {
                // ⌘↩: Start / Stop, or in automatic mode the output button.
                Command::ToggleSending => match core.state().sender.follow {
                    Some(follow) if follow.output_is_ours => core.switch_back_output(),
                    Some(_) => core.use_iphone_output(),
                    None if core.activity().0 => core.stop_sending(),
                    None => {
                        let device = core.settings().sender_device.clone();
                        core.start_sending(device)
                    }
                },
                Command::StartSending => {
                    let device = core.settings().sender_device.clone();
                    core.start_sending(device)
                }
                Command::StopSending => core.stop_sending(),
                Command::SetSendDevice(device) => core.set_capture_device(device.clone()),
                Command::SetSystemDevice { input, uid, .. } => core.set_system_device(*input, uid.clone()),
                Command::SetSystemVolume(value) => core.set_system_volume(*value),
                Command::SelectReceiver(receiver) => core.select_receiver(receiver.clone()),
                Command::SetQuality(raw) => core.set_quality(raw),
                Command::SetSendVolume(value) => core.set_sender_volume(*value),
                Command::ToggleMute => {
                    let muted = core.state().sender.muted;
                    core.set_sender_muted(!muted)
                }
                Command::SetMediaControl(enabled) => core.set_media_control(*enabled),
                Command::Media(command) => core.media_command(*command),
                Command::SetStatsLog(enabled) => core.set_stats_log(*enabled),
                Command::RefreshDevices => core.refresh_devices(),
                Command::SetFollowOutput(enabled) => core.set_follow_output(*enabled),
                Command::UseIphoneOutput => core.use_iphone_output(),
                Command::SwitchBackOutput => core.switch_back_output(),
                Command::ResumeStreaming => core.resume_streaming(),
                Command::StopAll => {
                    core.stop_all();
                    Ok(core.state())
                }
                Command::StartListening(mac) => core.start_receiving(Some(mac.clone())),
                Command::StopListening => core.stop_receiving(),
                Command::SetListenVolume(value) => core.set_receiver_volume(*value),
                Command::UseManualAddress(text) => core.use_manual_address(text),
                Command::UseReceivers => core.use_receivers(),
                Command::SetInternetQuality(raw) => core.set_internet_quality(raw),
                Command::Preference(PreferenceAction::SetLaunchAtLogin(enabled)) => core.set_launch_at_login(*enabled),
                Command::Preference(PreferenceAction::OpenLoginItems) => core.open_login_items(),
                Command::Preference(PreferenceAction::SetLatency(raw)) => core.set_latency(raw),
                Command::Preference(PreferenceAction::SetBtIdle { enabled, minutes }) => core.set_bt_idle(*enabled, *minutes),
                Command::Preference(PreferenceAction::SetDiagnosticLogs(enabled)) => core.set_diagnostic_logs(*enabled),
                Command::Preference(PreferenceAction::CheckForUpdates | PreferenceAction::InstallUpdate | PreferenceAction::ExportLogs) => {
                    unreachable!("handled before the core lock")
                }
                _ => unreachable!("every backend command is handled above"),
            }
        }?;
        Ok(self.with_state(ui))
    }

    fn mic_level(&self) -> f32 {
        let mut core = lock(&self.core);
        if self.closed.load(Ordering::SeqCst) {
            return -60.0;
        }
        core.mic_level().db as f32
    }

    fn send_level(&self) -> [f32; 2] {
        let mut core = lock(&self.core);
        // Never after shutdown, and never through `state()` (a state read
        // would start the automatic-mode sender again).
        if self.closed.load(Ordering::SeqCst) {
            return [0.0; 2];
        }
        core.send_level()
    }

    fn shutdown(&self) {
        let mut core = lock(&self.core);
        if !self.closed.swap(true, Ordering::SeqCst) {
            core.shutdown();
            if let Some(last) = lock(&self.last).as_mut() {
                last.sender.running = false;
                last.sender.streaming_to = None;
                last.receiver.running = false;
            }
            drop(core);
            self.services.apps.shutdown();
            self.services.handoff.shutdown();
        }
    }

    fn artwork(&self, key: &str) -> Option<Vec<u8>> {
        let core = lock(&self.core);
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        core.artwork_bytes(key).map(<[u8]>::to_vec)
    }

    fn bt_idle_line(&self) -> Option<String> {
        let mut core = lock(&self.core);
        if self.closed.load(Ordering::SeqCst) || !core.bt_idle_supported() {
            return None;
        }
        Some(core.bt_idle_menu_line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::demo::{self, DemoBackend, DEMO_BRIDGE};
    use suite_desktop_core::driver::DriverState;

    /// The tests run every palette command, "Export logs…" included: it
    /// must not drop ZIPs into the user's Downloads folder or open Finder.
    #[test]
    fn a_demo_backend_exports_no_logs_into_downloads() {
        let count = || {
            suite_desktop_core::diagnostics::downloads_dir()
                .and_then(|dir| std::fs::read_dir(dir).ok())
                .map(|entries| entries.filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().starts_with("Audio Suite logs")).count())
                .unwrap_or(0)
        };
        let before = count();
        backend().run(&Command::Preference(PreferenceAction::ExportLogs)).expect("runs");
        assert_eq!(count(), before, "no ZIP written");
    }

    fn backend() -> DemoBackend {
        demo::backend(Some("1.0"), false)
    }

    #[test]
    fn automatic_mode_maps_the_toggle_to_the_output_buttons() {
        let b = demo::backend(Some("1.0"), true);
        let s = b.snapshot();
        let follow = s.ui.sender.follow.expect("automatic mode runs at launch");
        assert!(!follow.output_is_ours);
        assert!(b.run(&Command::StartSending).is_err(), "manual Start is refused");
        let s = b.run(&Command::ToggleSending).unwrap();
        assert!(s.ui.sender.follow.unwrap().output_is_ours, "⌘↩ uses the iPhone as output");
        assert!(b.activity().0);
        let s = b.run(&Command::ToggleSending).unwrap();
        assert!(!s.ui.sender.follow.unwrap().output_is_ours, "⌘↩ again switches back");
        let s = b.run(&Command::SetFollowOutput(false)).unwrap();
        assert!(s.ui.sender.follow.is_none());
        assert!(b.run(&Command::StartSending).unwrap().ui.sender.running);
    }

    #[test]
    fn stop_all_in_automatic_mode_switches_the_output_back() {
        let b = demo::backend(Some("1.0"), true);
        b.run(&Command::UseIphoneOutput).unwrap();
        let s = b.run(&Command::StopAll).unwrap();
        let follow = s.ui.sender.follow.expect("the automatic sender keeps waiting");
        assert!(!follow.output_is_ours);
    }

    #[test]
    fn start_uses_the_bridge_by_default_and_stop_stops() {
        let b = backend();
        let s = b.run(&Command::StartSending).unwrap();
        assert!(s.ui.sender.running);
        assert_eq!(s.ui.sender.device, DEMO_BRIDGE);
        assert_eq!(b.activity(), (true, false));
        let s = b.run(&Command::ToggleSending).unwrap();
        assert!(!s.ui.sender.running);
    }

    #[test]
    fn mute_toggles_while_sending_and_is_refused_otherwise() {
        let b = backend();
        assert!(b.run(&Command::ToggleMute).is_err());
        b.run(&Command::StartSending).unwrap();
        assert!(b.run(&Command::ToggleMute).unwrap().ui.sender.muted);
        assert!(!b.run(&Command::ToggleMute).unwrap().ui.sender.muted);
    }

    #[test]
    fn now_playing_buttons_reach_this_macs_player() {
        use bridge_proto::media::MediaCommand;
        let b = backend();
        assert!(b.run(&Command::Media(MediaCommand::NextTrack)).is_err(), "no sender, nothing to control");
        let s = b.run(&Command::StartSending).unwrap();
        let playing = s.ui.media.now_playing.expect("the demo player plays");
        assert!(playing.playing);
        let s = b.run(&Command::Media(MediaCommand::Pause)).unwrap();
        assert!(!s.ui.media.now_playing.unwrap().playing, "paused");
        let s = b.run(&Command::Media(MediaCommand::NextTrack)).unwrap();
        assert_eq!(s.ui.media.now_playing.unwrap().title, "Demo Track 2");
        let s = b.run(&Command::Media(MediaCommand::PreviousTrack)).unwrap();
        assert_eq!(s.ui.media.now_playing.unwrap().title, "Demo Track");
        assert!(b.run(&Command::Media(MediaCommand::Play)).unwrap().ui.media.now_playing.unwrap().playing);
    }

    #[test]
    fn settings_commands_reach_the_core() {
        let b = backend();
        let s = b.run(&Command::SetSendVolume(0.5)).unwrap();
        assert_eq!(s.ui.settings.sender_volume, 0.5);
        let raw = s.ui.qualities.last().unwrap().value.clone();
        assert_eq!(b.run(&Command::SetQuality(raw.clone())).unwrap().ui.settings.quality, raw);
        assert!(b.run(&Command::SetQuality("nope".into())).is_err());
        let s = b.run(&Command::SetSendDevice(None)).unwrap();
        assert!(s.ui.settings.sender_default_input);
        let s = b.run(&Command::SelectReceiver(Some("Test Phone".into()))).unwrap();
        assert_eq!(s.ui.sender.selected_receiver.as_deref(), Some("Test Phone"));
    }

    #[test]
    fn driver_actions_update_the_snapshot() {
        let b = backend();
        assert_eq!(b.snapshot().driver.state, DriverState::Outdated);
        assert_eq!(b.run(&Command::InstallDriver).unwrap().driver.state, DriverState::Current);
        assert_eq!(b.run(&Command::RemoveDriver).unwrap().driver.state, DriverState::Missing);
    }

    #[test]
    fn shell_and_look_commands_are_refused() {
        let b = backend();
        assert!(b.run(&Command::Quit).is_err());
        assert!(b.run(&Command::ListNext).is_err());
    }

    #[test]
    fn nothing_restarts_after_shutdown() {
        let b = demo::backend(Some("1.0"), true);
        b.run(&Command::UseIphoneOutput).unwrap();
        assert!(b.snapshot().ui.sender.running);
        b.shutdown();
        // A late poll or command must not start the automatic sender again.
        assert!(!b.snapshot().ui.sender.running);
        assert_eq!(b.activity(), (false, false));
        assert!(b.run(&Command::UseIphoneOutput).is_err());
        assert!(!b.snapshot().ui.sender.running);
    }

    #[test]
    fn the_send_level_moves_only_while_the_phone_listens() {
        let b = demo::backend_with(Some("1.0"), false, |e| e.connect_after = 0.0);
        assert_eq!(b.send_level(), [0.0; 2], "no sender");
        b.run(&Command::StartSending).unwrap();
        let level = b.send_level();
        assert!(level.iter().all(|v| *v > 0.0 && *v <= 1.0), "{level:?}");
        b.run(&Command::ToggleMute).unwrap();
        assert_eq!(b.send_level(), [0.0; 2], "muted");
        b.run(&Command::ToggleMute).unwrap();
        b.shutdown();
        assert_eq!(b.send_level(), [0.0; 2], "nothing after shutdown");
    }

    #[test]
    fn stop_all_stops_the_sender() {
        let b = backend();
        b.run(&Command::StartSending).unwrap();
        let s = b.run(&Command::StopAll).unwrap();
        assert!(!s.ui.sender.running);
        b.shutdown();
    }
}
