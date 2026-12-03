//! The per-app mixer: which apps get a tap, when it runs, and how failures and the capture
//! permission are handled. Generic over the audio system ([`AudioSystem`]), so the whole state
//! machine is tested with a fake one; the Core Audio backend only creates, starts, stops and
//! destroys taps.
//!
//! Rules:
//! - Only an app whose settings are not neutral gets a tap. Every other app is never touched.
//! - A tap is rebuilt when the app's process objects, its output device or that device's
//!   sample rate change, and dropped (destroyed) when the app quits or returns to neutral.
//! - Its IO runs only while one of the app's processes runs output (plus [`IDLE_LINGER`]), so an
//!   idle app does not keep the output device busy (the Bluetooth idle timer watches it).
//! - Capture permission: until a tap has delivered one non-zero sample in this session, taps
//!   are created without muting the app and write silence ("probing"): if the permission is
//!   missing, the app keeps playing as before. The first signal switches every tap to
//!   muting the original and playing the processed audio. If [`PROBE_TIMEOUT`] of audio from a
//!   playing app was only digital silence, every tap is dropped and the UI asks the user to
//!   allow the permission and retry.
//! - A tap whose IO cannot start or whose callbacks stop for [`WATCHDOG`] is dropped, which
//!   gives the app its own output back; it is retried after [`RETRY_AFTER`].
//! - An output with input streams of its own (a headset, see [`crate::model::input_refusal`])
//!   is refused from the snapshot, before any tap exists: the app is never muted for it, nothing
//!   is created or retried while it stays the output, and the row shows why. A tap already on
//!   that device (it gained inputs) is dropped.

use crate::catalog::{choose_output, group_apps, AppEntry};
use crate::channel::TapChannel;
use crate::model::{ObjectId, OutputDevice, SystemSnapshot};
use crate::presets::EqPreset;
use crate::settings::{AppSettings, AppSettingsStore};
use crate::view::{AppRow, AppsView, PresetOption};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// How long a tap's IO keeps running after the app stopped playing.
pub const IDLE_LINGER: Duration = Duration::from_secs(5);
/// Running IO with no callback for this long counts as a failed tap.
pub const WATCHDOG: Duration = Duration::from_secs(2);
/// A failed tap is tried again after this long (unless something changes earlier).
pub const RETRY_AFTER: Duration = Duration::from_secs(10);
/// Seconds of tapped audio from a playing app that may be only silence before the capture
/// permission is presumed missing.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// What a backend creates a tap from.
#[derive(Clone, Debug, PartialEq)]
pub struct TapRequest {
    /// Settings key of the app.
    pub key: String,
    /// Display name (for the tap and aggregate device names).
    pub name: String,
    /// The app's process objects; the tap mixes them down to stereo.
    pub process_objects: Vec<ObjectId>,
    /// Where the processed audio is played.
    pub output: OutputDevice,
    /// Whether the tap mutes the app's own output (false while probing the permission).
    pub mute_original: bool,
}

/// A live tap (tap, aggregate device and IO callback). Dropping it destroys all three.
pub trait TapControl {
    /// Starts the IO callback.
    fn start(&mut self) -> Result<(), String>;
    /// Stops the IO callback (the tap stays, so the app stays muted if it was).
    fn stop(&mut self);
    /// Switches whether the app's own output is muted.
    fn set_mute_original(&mut self, mute: bool) -> Result<(), String>;
}

/// The audio system: reads processes and devices, creates taps.
pub trait AudioSystem {
    type Tap: TapControl;
    /// Reads every process object, the default output and the devices in use.
    fn snapshot(&mut self) -> Result<SystemSnapshot, String>;
    /// Whether one process object runs output now (the fast path between snapshots).
    fn running_output(&mut self, process_object: ObjectId) -> Option<bool>;
    /// Creates a stopped tap for `request` whose callback renders through `channel`.
    fn create_tap(&mut self, request: &TapRequest, channel: Arc<TapChannel>) -> Result<Self::Tap, String>;
}

/// What is known about the System Audio Recording permission in this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureAccess {
    /// No tap has delivered audio yet: taps probe without muting.
    Unknown,
    /// A tap delivered audio: taps mute the app and play the processed audio.
    Granted,
    /// Taps delivered only silence from a playing app; nothing is tapped until a retry.
    NoAudio,
}

/// Identity of a tap: rebuilt when any part changes.
#[derive(Clone, Debug, PartialEq)]
struct Signature {
    objects: Vec<ObjectId>,
    output_uid: String,
    sample_rate: f64,
    input_streams: Option<u32>,
}

struct ActiveTap<T> {
    tap: T,
    channel: Arc<TapChannel>,
    signature: Signature,
    sample_rate: f64,
    mute_original: bool,
    running: bool,
    /// When the app was last seen playing.
    last_playing: Option<Duration>,
    /// Callback count and when it last moved (watchdog).
    last_callbacks: u64,
    last_progress: Duration,
}

struct Failure {
    signature: Option<Signature>,
    at: Duration,
    message: String,
    /// False for a refused output: neither time nor Retry changes it, only another output.
    retryable: bool,
}

/// The mixer. Time is passed in (`now`, from any monotonic origin), so tests drive it.
pub struct Mixer<S: AudioSystem, St: AppSettingsStore> {
    system: S,
    store: St,
    own_pid: i32,
    settings: BTreeMap<String, AppSettings>,
    snapshot: SystemSnapshot,
    apps: BTreeMap<String, AppEntry>,
    /// Apps seen playing in this session (listed until they quit).
    seen: BTreeSet<String>,
    taps: BTreeMap<String, ActiveTap<S::Tap>>,
    failures: BTreeMap<String, Failure>,
    access: CaptureAccess,
    system_error: Option<String>,
    save_error: Option<String>,
}

impl<S: AudioSystem, St: AppSettingsStore> Mixer<S, St> {
    /// A mixer over `system`, with settings from `store`. `own_pid` is never tapped.
    pub fn new(system: S, store: St, own_pid: i32) -> Self {
        let settings = store.load();
        Self {
            system,
            store,
            own_pid,
            settings,
            snapshot: SystemSnapshot::default(),
            apps: BTreeMap::new(),
            seen: BTreeSet::new(),
            taps: BTreeMap::new(),
            failures: BTreeMap::new(),
            access: CaptureAccess::Unknown,
            system_error: None,
            save_error: None,
        }
    }

    pub fn access(&self) -> CaptureAccess {
        self.access
    }

    /// Keys of the apps with a live tap.
    pub fn tapped(&self) -> Vec<String> {
        self.taps.keys().cloned().collect()
    }

    /// Whether the tap of `key` runs its IO.
    pub fn is_running(&self, key: &str) -> bool {
        self.taps.get(key).is_some_and(|t| t.running)
    }

    /// The settings of `key` (defaults when none are stored).
    pub fn settings(&self, key: &str) -> AppSettings {
        self.settings.get(key).cloned().unwrap_or_default()
    }

    /// Full update: reads the audio system, then reconciles the taps.
    pub fn refresh(&mut self, now: Duration) {
        match self.system.snapshot() {
            Ok(snapshot) => {
                self.system_error = None;
                self.apps = group_apps(&snapshot, self.own_pid);
                self.snapshot = snapshot;
                self.seen.retain(|key| self.apps.contains_key(key));
                for (key, entry) in &self.apps {
                    if entry.running_output() {
                        self.seen.insert(key.clone());
                    }
                }
            }
            Err(message) => self.system_error = Some(message),
        }
        self.reconcile(now);
    }

    /// Fast update between refreshes: the running flag of tapped apps, starting and stopping
    /// their IO, the watchdog and the permission probe.
    pub fn poll(&mut self, now: Duration) {
        let keys: Vec<String> = self.taps.keys().cloned().collect();
        for key in keys {
            let Some(entry) = self.apps.get_mut(&key) else { continue };
            for process in &mut entry.processes {
                if let Some(running) = self.system.running_output(process.object_id) {
                    process.running_output = running;
                }
            }
            if entry.running_output() {
                self.seen.insert(key);
            }
        }
        self.drive(now);
    }

    /// Creates, rebuilds and drops taps to match settings, apps and outputs.
    fn reconcile(&mut self, now: Duration) {
        let mut wanted: BTreeMap<String, (Signature, TapRequest)> = BTreeMap::new();
        let mut refused: BTreeMap<String, String> = BTreeMap::new();
        if self.access != CaptureAccess::NoAudio {
            for (key, entry) in &self.apps {
                let settings = self.settings(key);
                if settings.is_neutral() {
                    continue;
                }
                let Some(output) = choose_output(entry, &self.snapshot) else { continue };
                if let Some(reason) = output.refusal() {
                    refused.insert(key.clone(), reason);
                    continue;
                }
                let signature = Signature {
                    objects: entry.object_ids(),
                    output_uid: output.uid.clone(),
                    sample_rate: output.sample_rate,
                    input_streams: output.input_streams,
                };
                let request = TapRequest {
                    key: key.clone(),
                    name: entry.name.clone(),
                    process_objects: signature.objects.clone(),
                    output: output.clone(),
                    mute_original: self.access == CaptureAccess::Granted,
                };
                wanted.insert(key.clone(), (signature, request));
            }
        }

        // Drop taps that are no longer wanted or whose identity changed.
        self.taps.retain(|key, tap| wanted.get(key).is_some_and(|(signature, _)| *signature == tap.signature));
        self.failures.retain(|key, _| wanted.contains_key(key));
        for (key, message) in refused {
            self.failures.insert(key, Failure { signature: None, at: now, message, retryable: false });
        }

        for (key, (signature, request)) in wanted {
            if self.taps.contains_key(&key) {
                continue;
            }
            if let Some(failure) = self.failures.get(&key) {
                let same = failure.signature.as_ref() == Some(&signature);
                if same && now.saturating_sub(failure.at) < RETRY_AFTER {
                    continue;
                }
            }
            let settings = self.settings(&key);
            let channel = Arc::new(TapChannel::new(
                settings.target_gain(),
                settings.preset,
                self.access == CaptureAccess::Granted,
            ));
            match self.system.create_tap(&request, Arc::clone(&channel)) {
                Ok(tap) => {
                    self.failures.remove(&key);
                    self.taps.insert(
                        key,
                        ActiveTap {
                            tap,
                            channel,
                            sample_rate: signature.sample_rate,
                            signature,
                            mute_original: request.mute_original,
                            running: false,
                            last_playing: None,
                            last_callbacks: 0,
                            last_progress: now,
                        },
                    );
                }
                Err(message) => self.fail(&key, Some(signature), now, format!("could not tap the app: {message}")),
            }
        }
        self.drive(now);
    }

    fn fail(&mut self, key: &str, signature: Option<Signature>, now: Duration, message: String) {
        self.taps.remove(key);
        self.failures.insert(key.to_string(), Failure { signature, at: now, message, retryable: true });
    }

    /// Runs IO while the app plays, checks the watchdog and the permission probe.
    fn drive(&mut self, now: Duration) {
        let mut failed = Vec::new();
        for (key, active) in &mut self.taps {
            let playing = self.apps.get(key).is_some_and(AppEntry::running_output);
            if playing {
                active.last_playing = Some(now);
            }
            let wanted = active.last_playing.is_some_and(|at| now.saturating_sub(at) < IDLE_LINGER);
            if wanted && !active.running {
                if let Err(message) = active.tap.start() {
                    failed.push((key.clone(), format!("could not start the app's audio: {message}")));
                    continue;
                }
                active.running = true;
                active.last_callbacks = active.channel.stats().callbacks;
                active.last_progress = now;
            } else if !wanted && active.running {
                active.tap.stop();
                active.running = false;
            }
            if active.running {
                let callbacks = active.channel.stats().callbacks;
                if callbacks != active.last_callbacks {
                    active.last_callbacks = callbacks;
                    active.last_progress = now;
                } else if now.saturating_sub(active.last_progress) >= WATCHDOG {
                    failed.push((key.clone(), "the app's audio stopped flowing".to_string()));
                }
            }
        }
        for (key, message) in failed {
            let signature = self.taps.get(&key).map(|t| t.signature.clone());
            self.fail(&key, signature, now, message);
        }
        self.probe();
    }

    /// The permission probe (see the module docs).
    fn probe(&mut self) {
        if self.access != CaptureAccess::Unknown {
            return;
        }
        if self.taps.values().any(|t| t.channel.stats().nonzero_frames > 0) {
            self.access = CaptureAccess::Granted;
            let mut broken = Vec::new();
            for (key, active) in &mut self.taps {
                match active.tap.set_mute_original(true) {
                    Ok(()) => {
                        active.mute_original = true;
                        active.channel.set_output_enabled(true);
                    }
                    Err(_) => broken.push(key.clone()),
                }
            }
            // A tap that cannot switch is rebuilt muted on the next reconcile.
            for key in broken {
                self.taps.remove(&key);
            }
            return;
        }
        let silent_too_long = self.taps.values().any(|t| {
            let stats = t.channel.stats();
            t.sample_rate > 0.0 && stats.frames as f64 / t.sample_rate >= PROBE_TIMEOUT.as_secs_f64()
        });
        if silent_too_long {
            self.access = CaptureAccess::NoAudio;
            self.taps.clear();
        }
    }

    /// After the user allowed the permission (or to retry failed taps): forgets failures and
    /// the "no audio" verdict and reconciles.
    pub fn retry(&mut self, now: Duration) {
        if self.access == CaptureAccess::NoAudio {
            self.access = CaptureAccess::Unknown;
        }
        self.failures.clear();
        self.reconcile(now);
    }

    fn update(&mut self, key: &str, now: Duration, change: impl FnOnce(&mut AppSettings)) -> Result<(), String> {
        let key = key.trim();
        if key.is_empty() {
            return Err("no app given".into());
        }
        let mut settings = self.settings(key);
        change(&mut settings);
        settings = settings.sanitized();
        if let Some(entry) = self.apps.get(key) {
            settings.name = Some(entry.name.clone());
        }
        if let Some(active) = self.taps.get(key) {
            active.channel.set_params(settings.target_gain(), settings.preset);
        }
        if settings.is_neutral() {
            self.settings.remove(key);
        } else {
            self.settings.insert(key.to_string(), settings);
        }
        self.failures.remove(key);
        self.save_error = self.store.save(&self.settings).err();
        self.reconcile(now);
        Ok(())
    }

    /// Sets the volume of `key` (`0.0..=1.0`).
    pub fn set_volume(&mut self, key: &str, volume: f32, now: Duration) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("invalid volume".into());
        }
        self.update(key, now, |s| s.volume = volume)
    }

    pub fn set_muted(&mut self, key: &str, muted: bool, now: Duration) -> Result<(), String> {
        self.update(key, now, |s| s.muted = muted)
    }

    /// Sets the EQ preset of `key` by its id.
    pub fn set_preset(&mut self, key: &str, preset: &str, now: Duration) -> Result<(), String> {
        let preset = EqPreset::from_id(preset).ok_or_else(|| format!("unknown EQ preset \"{preset}\""))?;
        self.update(key, now, |s| s.preset = preset)
    }

    /// Back to neutral: the tap is dropped and the app plays untouched.
    pub fn reset(&mut self, key: &str, now: Duration) -> Result<(), String> {
        self.update(key, now, |s| *s = AppSettings::default())
    }

    /// Drops every tap (quit). Settings stay stored.
    pub fn shutdown(&mut self) {
        self.taps.clear();
    }

    /// What the tray shows.
    pub fn view(&self) -> AppsView {
        let mut apps: Vec<AppRow> = self
            .apps
            .iter()
            .filter(|(key, _)| self.seen.contains(*key) || self.taps.contains_key(*key))
            .map(|(key, entry)| {
                let settings = self.settings(key);
                let active = self.taps.get(key);
                AppRow {
                    key: key.clone(),
                    name: entry.name.clone(),
                    volume: settings.volume,
                    muted: settings.muted,
                    preset: settings.preset.id(),
                    playing: entry.running_output(),
                    processing: active.is_some_and(|t| t.running && t.mute_original),
                    error: self.failures.get(key).map(|f| f.message.clone()),
                }
            })
            .collect();
        apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.key.cmp(&b.key)));
        let notice = match self.access {
            CaptureAccess::NoAudio => Some(NO_AUDIO_NOTICE.to_string()),
            _ => self.system_error.clone().or_else(|| self.save_error.clone()),
        };
        AppsView {
            supported: true,
            notice,
            needs_retry: self.access == CaptureAccess::NoAudio || self.failures.values().any(|f| f.retryable),
            apps,
            presets: EqPreset::ALL.iter().map(|p| PresetOption { id: p.id(), label: p.label() }).collect(),
        }
    }
}

/// Shown when the probe heard only silence.
pub const NO_AUDIO_NOTICE: &str = "Audio Suite received no audio from the app. Allow it in System Settings > \
Privacy & Security > Screen & System Audio Recording (System Audio Recording Only), then press Retry.";

#[cfg(test)]
mod tests;
