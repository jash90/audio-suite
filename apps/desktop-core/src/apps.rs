//! The "Apps" section: per-app volume, mute and EQ preset (`app-audio`).
//!
//! [`AppsPanel`] holds the per-app stage with its own lock, apart from
//! [`crate::AppCore`]: the window's "Stop sending and receiving" leaves it
//! alone, quitting releases it ([`AppsPanel::shutdown`]). Both shells (Tauri
//! and the native window) hold one and forward to it.
//!
//! Everything that protects the user's audio lives in `app-audio` and stays
//! there: an output with input streams of its own (a headset, Bluetooth in
//! its call profile) is refused before any tap is created, so an app is never
//! muted for it. The panel only forwards.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use app_audio::{AppAudio, FileAppSettingsStore};

pub use app_audio::view::PresetOption;
pub use app_audio::{AppRow, AppsView, EqPreset};

/// The per-app stage behind one lock; clones share it.
#[derive(Clone)]
pub struct AppsPanel {
    audio: Arc<Mutex<AppAudio>>,
}

impl AppsPanel {
    /// Starts the platform stage; its settings live next to the tray's
    /// (`app-audio.json` beside `desktop.json`). Never fails: without a
    /// stage the view says why and every command returns that reason.
    pub fn start(settings_file: &Path) -> Self {
        Self::with(AppAudio::start(FileAppSettingsStore::beside(settings_file)))
    }

    /// A panel over `audio` (tests, demo runs, other platforms).
    pub fn with(audio: AppAudio) -> Self {
        Self { audio: Arc::new(Mutex::new(audio)) }
    }

    /// A panel without per-app audio (other platforms, demo runs).
    pub fn unsupported() -> Self {
        Self::with(AppAudio::unsupported())
    }

    fn lock(&self) -> MutexGuard<'_, AppAudio> {
        self.audio.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> AppsView {
        self.lock().view()
    }

    /// `volume`: 0.0 ..= 1.0.
    pub fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String> {
        self.lock().set_volume(key, volume)
    }

    pub fn set_muted(&self, key: &str, muted: bool) -> Result<AppsView, String> {
        self.lock().set_muted(key, muted)
    }

    /// `preset`: an [`EqPreset`] id.
    pub fn set_preset(&self, key: &str, preset: &str) -> Result<AppsView, String> {
        self.lock().set_preset(key, preset)
    }

    /// Back to 100 % and Flat (the app is no longer touched).
    pub fn reset(&self, key: &str) -> Result<AppsView, String> {
        self.lock().reset(key)
    }

    pub fn retry(&self) -> Result<AppsView, String> {
        self.lock().retry()
    }

    /// Releases every tap (quit, exit). Safe to call more than once.
    pub fn shutdown(&self) {
        self.lock().shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A stage that records calls; nothing touches Core Audio.
    struct Fake {
        view: AppsView,
        shutdowns: Arc<AtomicUsize>,
    }

    impl app_audio::Stage for Fake {
        fn view(&self) -> AppsView {
            self.view.clone()
        }
        fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String> {
            let mut view = self.view.clone();
            let row = view.apps.iter_mut().find(|a| a.key == key).ok_or("no such app")?;
            row.volume = volume;
            Ok(view)
        }
        fn set_muted(&self, _: &str, _: bool) -> Result<AppsView, String> {
            Ok(self.view.clone())
        }
        fn set_preset(&self, _: &str, preset: &str) -> Result<AppsView, String> {
            EqPreset::from_id(preset).map(|_| self.view.clone()).ok_or_else(|| format!("unknown preset {preset}"))
        }
        fn reset(&self, _: &str) -> Result<AppsView, String> {
            Ok(self.view.clone())
        }
        fn retry(&self) -> AppsView {
            self.view.clone()
        }
        fn shutdown(&mut self) {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn row(key: &str) -> AppRow {
        AppRow {
            key: key.into(),
            name: "Player".into(),
            volume: 1.0,
            muted: false,
            preset: "flat",
            playing: true,
            processing: false,
            error: None,
        }
    }

    #[test]
    fn commands_reach_the_stage_and_clones_share_it() {
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let view = AppsView { supported: true, apps: vec![row("com.example.player")], ..AppsView::default() };
        let panel = AppsPanel::with(AppAudio::with_stage(Box::new(Fake { view, shutdowns: shutdowns.clone() })));
        let other = panel.clone();
        assert_eq!(other.set_volume("com.example.player", 0.25).unwrap().apps[0].volume, 0.25);
        assert!(panel.set_volume("missing", 0.5).is_err());
        assert!(panel.set_preset("com.example.player", "nope").is_err());
        assert!(panel.view().supported);
        panel.shutdown();
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn without_a_stage_the_section_is_hidden_and_commands_fail() {
        let panel = AppsPanel::unsupported();
        assert!(!panel.view().supported);
        assert!(panel.set_muted("a", true).is_err());
        assert!(panel.retry().is_err());
        panel.shutdown();
    }
}
