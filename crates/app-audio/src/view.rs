//! What the tray's "Apps" section shows (serialised for the web view, camelCase).

use serde::Serialize;

/// The "Apps" section.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppsView {
    /// False on platforms without per-app audio (the section is hidden).
    pub supported: bool,
    /// A message for the whole section (permission hint, system or save error).
    pub notice: Option<String>,
    /// Show a Retry button.
    pub needs_retry: bool,
    /// Apps that played in this session or have a live tap, sorted by name.
    pub apps: Vec<AppRow>,
    /// The EQ presets, in menu order.
    pub presets: Vec<PresetOption>,
}

impl AppsView {
    /// The view on a platform without per-app audio.
    pub fn unsupported() -> Self {
        Self::default()
    }
}

/// One app.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRow {
    /// Settings key (bundle identifier or `exe:<name>`); the commands take it back.
    pub key: String,
    pub name: String,
    /// `0.0..=1.0`.
    pub volume: f32,
    pub muted: bool,
    /// Preset id.
    pub preset: &'static str,
    /// The app is playing now.
    pub playing: bool,
    /// Its audio runs through the stage now.
    pub processing: bool,
    /// Why the app's tap failed, if it did.
    pub error: Option<String>,
}

/// One EQ preset in the menu.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PresetOption {
    pub id: &'static str,
    pub label: &'static str,
}
