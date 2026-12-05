//! Per-application volume and EQ (milestone M7b).
//!
//! Each app whose settings are not neutral gets a Core Audio process tap that mutes its own
//! output; the tap feeds a private aggregate device whose main sub-device is the output the app
//! was playing to, and one IO callback runs tap input through EQ, gain and limiter (`crates/dsp`)
//! to that output. See `docs/reports/m7b-report.md`.
//!
//! - Pure and tested on every platform: [`model`], [`catalog`] (grouping, output choice,
//!   diffing), [`settings`] (per-bundle-id persistence), [`presets`], [`channel`] (lock-free
//!   parameter hand-over), [`render`] (the realtime chain), [`mixer`] (the state machine over
//!   the [`AudioSystem`] trait), [`service`] (its worker thread) and [`view`].
//! - `macos` (macOS only): the thin Core Audio layer behind [`AudioSystem`].
//! - [`AppAudio`]: what the tray app holds; on other platforms it reports "unsupported".

pub mod catalog;
pub mod channel;
pub mod mixer;
pub mod model;
pub mod presets;
pub mod render;
pub mod service;
pub mod settings;
pub mod view;

#[cfg(target_os = "macos")]
pub mod macos;

pub use mixer::{AudioSystem, CaptureAccess, Mixer, TapControl, TapRequest};
pub use presets::EqPreset;
pub use settings::{AppSettings, AppSettingsStore, FileAppSettingsStore, MemoryAppSettingsStore};
pub use view::{AppRow, AppsView};

/// Message of every command on a platform without per-app audio.
pub const UNSUPPORTED: &str = "per-app volume needs macOS 14.2 or later";

/// Name prefix of the aggregate device each tap gets ("Audio Suite app audio 0", ...). The
/// aggregates are private, which hides them from other processes but not from this one: its
/// own device lists (cpal's included) show them, so a device picker of this app filters them
/// out with [`is_own_aggregate_device`].
pub const AGGREGATE_NAME_PREFIX: &str = "Audio Suite app audio ";

/// Whether a device of this name is one of this crate's tap aggregates (never a device to
/// capture, play to or offer).
pub fn is_own_aggregate_device(name: &str) -> bool {
    name.starts_with(AGGREGATE_NAME_PREFIX)
}

/// What [`AppAudio`] drives: a running [`service::AppAudioService`] (or a test double).
pub trait Stage: Send {
    fn view(&self) -> AppsView;
    fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String>;
    fn set_muted(&self, key: &str, muted: bool) -> Result<AppsView, String>;
    fn set_preset(&self, key: &str, preset: &str) -> Result<AppsView, String>;
    fn reset(&self, key: &str) -> Result<AppsView, String>;
    fn retry(&self) -> AppsView;
    fn shutdown(&mut self);
}

impl<S, St> Stage for service::AppAudioService<S, St>
where
    S: AudioSystem + Send + 'static,
    S::Tap: Send,
    St: AppSettingsStore + Send + 'static,
{
    fn view(&self) -> AppsView {
        service::AppAudioService::view(self)
    }
    fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String> {
        service::AppAudioService::set_volume(self, key, volume)
    }
    fn set_muted(&self, key: &str, muted: bool) -> Result<AppsView, String> {
        service::AppAudioService::set_muted(self, key, muted)
    }
    fn set_preset(&self, key: &str, preset: &str) -> Result<AppsView, String> {
        service::AppAudioService::set_preset(self, key, preset)
    }
    fn reset(&self, key: &str) -> Result<AppsView, String> {
        service::AppAudioService::reset(self, key)
    }
    fn retry(&self) -> AppsView {
        service::AppAudioService::retry(self)
    }
    fn shutdown(&mut self) {
        service::AppAudioService::shutdown(self)
    }
}

/// The per-app stage as the tray app holds it. Without a stage (other platforms, or the
/// worker could not start) the view says so and every command returns that error.
pub struct AppAudio {
    stage: Option<Box<dyn Stage>>,
    error: String,
}

impl AppAudio {
    /// Starts the platform stage with settings in `store`. Never fails (see [`AppAudio`]).
    pub fn start(store: FileAppSettingsStore) -> Self {
        #[cfg(target_os = "macos")]
        {
            let mixer = Mixer::new(macos::CoreAudioSystem::new(), store, std::process::id() as i32);
            match service::AppAudioService::start(mixer) {
                Ok(service) => Self::with_stage(Box::new(service)),
                Err(error) => Self { stage: None, error },
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = store;
            Self::unsupported()
        }
    }

    /// A stage that is not available on this platform.
    pub fn unsupported() -> Self {
        Self { stage: None, error: UNSUPPORTED.into() }
    }

    pub fn with_stage(stage: Box<dyn Stage>) -> Self {
        Self { stage: Some(stage), error: String::new() }
    }

    fn stage(&self) -> Result<&dyn Stage, String> {
        self.stage.as_deref().ok_or_else(|| self.error.clone())
    }

    pub fn view(&self) -> AppsView {
        match &self.stage {
            Some(stage) => stage.view(),
            None if self.error == UNSUPPORTED => AppsView::unsupported(),
            None => AppsView { notice: Some(self.error.clone()), ..AppsView::unsupported() },
        }
    }

    pub fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String> {
        self.stage()?.set_volume(key, volume)
    }

    pub fn set_muted(&self, key: &str, muted: bool) -> Result<AppsView, String> {
        self.stage()?.set_muted(key, muted)
    }

    pub fn set_preset(&self, key: &str, preset: &str) -> Result<AppsView, String> {
        self.stage()?.set_preset(key, preset)
    }

    pub fn reset(&self, key: &str) -> Result<AppsView, String> {
        self.stage()?.reset(key)
    }

    pub fn retry(&self) -> Result<AppsView, String> {
        Ok(self.stage()?.retry())
    }

    /// Releases every tap and stops the worker (quit). Idempotent.
    pub fn shutdown(&mut self) {
        if let Some(stage) = self.stage.as_mut() {
            stage.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_stage_commands_fail_and_the_view_is_hidden() {
        let mut audio = AppAudio::unsupported();
        assert!(!audio.view().supported);
        assert!(audio.view().notice.is_none());
        assert_eq!(audio.set_volume("a", 0.5).unwrap_err(), UNSUPPORTED);
        assert!(audio.retry().is_err());
        audio.shutdown();
        let failed = AppAudio { stage: None, error: "thread failed".into() };
        assert_eq!(failed.view().notice.as_deref(), Some("thread failed"));
    }
}
