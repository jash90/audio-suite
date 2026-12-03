//! Per-app settings (volume, mute, EQ preset) keyed by bundle identifier, and their
//! persistence in a JSON file of their own (`app-audio.json` next to the tray's settings).

use crate::presets::EqPreset;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Highest volume: the stage only attenuates (EQ boosts are caught by the limiter).
pub const MAX_VOLUME: f32 = 1.0;

/// The settings of one app.
#[derive(Clone, Debug, PartialEq)]
pub struct AppSettings {
    /// Slider position `0.0..=1.0`; the gain is `volume²` (see [`AppSettings::target_gain`]).
    pub volume: f32,
    /// Muted: the app's audio is replaced by silence.
    pub muted: bool,
    /// EQ preset.
    pub preset: EqPreset,
    /// The name last shown, so the file stays readable.
    pub name: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self { volume: MAX_VOLUME, muted: false, preset: EqPreset::Flat, name: None }
    }
}

impl AppSettings {
    /// True when the settings leave the app untouched. Such an app gets no tap at all.
    pub fn is_neutral(&self) -> bool {
        !self.muted && self.preset == EqPreset::Flat && self.volume >= MAX_VOLUME - 1e-4
    }

    /// Volume clamped to `0.0..=1.0` (a non-finite value becomes full volume).
    pub fn sanitized(mut self) -> Self {
        self.volume = if self.volume.is_finite() { self.volume.clamp(0.0, MAX_VOLUME) } else { MAX_VOLUME };
        self
    }

    /// The linear gain for the render thread: 0 when muted, else `volume²`. The square gives a
    /// roughly even loudness taper (-6 dB at 71 %, -20 dB at 32 %, -40 dB at 10 %).
    pub fn target_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            let v = self.volume.clamp(0.0, MAX_VOLUME);
            v * v
        }
    }
}

/// On-disk form of one entry; lenient, so one bad value never drops the whole file.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct StoredApp {
    volume: Option<f32>,
    muted: bool,
    preset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct StoredFile {
    version: u32,
    apps: BTreeMap<String, serde_json::Value>,
}

/// Current file format version.
pub const FILE_VERSION: u32 = 1;

/// Parses the settings file. Unknown fields are ignored, a bad entry is skipped, an unknown
/// preset becomes flat, volumes are clamped and neutral entries are dropped.
pub fn from_json(text: &str) -> BTreeMap<String, AppSettings> {
    let Ok(file) = serde_json::from_str::<StoredFile>(text) else { return BTreeMap::new() };
    file.apps
        .into_iter()
        .filter(|(key, _)| !key.trim().is_empty())
        .filter_map(|(key, value)| {
            let stored: StoredApp = serde_json::from_value(value).ok()?;
            let settings = AppSettings {
                volume: stored.volume.unwrap_or(MAX_VOLUME),
                muted: stored.muted,
                preset: EqPreset::from_id(&stored.preset).unwrap_or_default(),
                name: stored.name.filter(|n| !n.trim().is_empty()),
            }
            .sanitized();
            (!settings.is_neutral()).then_some((key, settings))
        })
        .collect()
}

/// Serialises `apps`, leaving out neutral entries.
pub fn to_json(apps: &BTreeMap<String, AppSettings>) -> String {
    let apps = apps
        .iter()
        .filter(|(_, s)| !s.is_neutral())
        .map(|(key, s)| {
            let stored = StoredApp {
                volume: Some(s.volume),
                muted: s.muted,
                preset: s.preset.id().to_string(),
                name: s.name.clone(),
            };
            (key.clone(), serde_json::to_value(stored).unwrap_or_default())
        })
        .collect();
    serde_json::to_string_pretty(&StoredFile { version: FILE_VERSION, apps }).unwrap_or_default()
}

/// Where per-app settings are kept.
pub trait AppSettingsStore {
    /// Every stored app (neutral entries are never returned).
    fn load(&self) -> BTreeMap<String, AppSettings>;
    /// Replaces the stored apps.
    fn save(&mut self, apps: &BTreeMap<String, AppSettings>) -> Result<(), String>;
}

/// A JSON file, written atomically (temporary file, then rename).
#[derive(Clone, Debug)]
pub struct FileAppSettingsStore {
    path: PathBuf,
}

/// File name of the per-app settings, next to the tray's own settings file.
pub const FILE_NAME: &str = "app-audio.json";

impl FileAppSettingsStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The store beside another settings file (`<dir>/app-audio.json`).
    pub fn beside(settings_file: &Path) -> Self {
        Self::new(settings_file.with_file_name(FILE_NAME))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl AppSettingsStore for FileAppSettingsStore {
    fn load(&self) -> BTreeMap<String, AppSettings> {
        fs::read_to_string(&self.path).map(|text| from_json(&text)).unwrap_or_default()
    }

    fn save(&mut self, apps: &BTreeMap<String, AppSettings>) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("saving per-app settings: {e}");
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(failed)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, to_json(apps)).map_err(failed)?;
        fs::rename(&tmp, &self.path).map_err(failed)
    }
}

/// An in-memory store (tests, and platforms without a settings directory).
#[derive(Clone, Debug, Default)]
pub struct MemoryAppSettingsStore {
    /// The saved apps, shared so a test can look at them.
    pub saved: Arc<Mutex<BTreeMap<String, AppSettings>>>,
    /// When set, `save` fails with this message.
    pub fail_with: Option<String>,
}

impl AppSettingsStore for MemoryAppSettingsStore {
    fn load(&self) -> BTreeMap<String, AppSettings> {
        self.saved.lock().map(|m| m.clone()).unwrap_or_default()
    }

    fn save(&mut self, apps: &BTreeMap<String, AppSettings>) -> Result<(), String> {
        if let Some(message) = &self.fail_with {
            return Err(message.clone());
        }
        let kept = apps.iter().filter(|(_, s)| !s.is_neutral()).map(|(k, s)| (k.clone(), s.clone())).collect();
        *self.saved.lock().map_err(|_| "store poisoned".to_string())? = kept;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(volume: f32) -> AppSettings {
        AppSettings { volume, ..AppSettings::default() }
    }

    #[test]
    fn defaults_are_neutral_and_any_change_is_not() {
        assert!(AppSettings::default().is_neutral());
        assert!(!quiet(0.5).is_neutral());
        assert!(!AppSettings { muted: true, ..AppSettings::default() }.is_neutral());
        assert!(!AppSettings { preset: EqPreset::Voice, ..AppSettings::default() }.is_neutral());
    }

    #[test]
    fn gain_is_the_square_of_the_volume_and_zero_when_muted() {
        assert_eq!(quiet(1.0).target_gain(), 1.0);
        assert!((quiet(0.5).target_gain() - 0.25).abs() < 1e-6);
        assert_eq!(quiet(0.0).target_gain(), 0.0);
        assert_eq!(AppSettings { muted: true, ..quiet(0.8) }.target_gain(), 0.0);
    }

    #[test]
    fn volume_is_clamped() {
        assert_eq!(quiet(3.0).sanitized().volume, 1.0);
        assert_eq!(quiet(-1.0).sanitized().volume, 0.0);
        assert_eq!(quiet(f32::NAN).sanitized().volume, 1.0);
    }

    #[test]
    fn json_round_trip_drops_neutral_entries() {
        let mut apps = BTreeMap::new();
        apps.insert("org.example.player".to_string(), AppSettings { name: Some("Player".into()), ..quiet(0.3) });
        apps.insert("org.example.voice".to_string(), AppSettings { preset: EqPreset::Voice, ..AppSettings::default() });
        apps.insert("org.example.neutral".to_string(), AppSettings::default());
        let back = from_json(&to_json(&apps));
        assert_eq!(back.len(), 2);
        assert_eq!(back["org.example.player"], apps["org.example.player"]);
        assert_eq!(back["org.example.voice"].preset, EqPreset::Voice);
        assert!(!back.contains_key("org.example.neutral"));
    }

    #[test]
    fn bad_input_is_tolerated_entry_by_entry() {
        assert!(from_json("not json").is_empty());
        assert!(from_json("{}").is_empty());
        let text = r#"{"version": 9, "future": true, "apps": {
            "a": {"volume": 0.5, "preset": "no_such_preset"},
            "b": {"volume": "loud"},
            "c": {"muted": true, "extra": 1},
            "": {"muted": true},
            "d": {"volume": 7}
        }}"#;
        let apps = from_json(text);
        assert_eq!(apps["a"].volume, 0.5);
        assert_eq!(apps["a"].preset, EqPreset::Flat);
        assert!(!apps.contains_key("b"), "a malformed entry is skipped");
        assert!(apps["c"].muted);
        assert!(!apps.contains_key(""));
        assert!(!apps.contains_key("d"), "volume 7 clamps to 1.0, which is neutral");
    }

    #[test]
    fn file_store_writes_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("app-audio-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = FileAppSettingsStore::beside(&dir.join("nested").join("desktop.json"));
        assert_eq!(store.path().file_name().and_then(|n| n.to_str()), Some(FILE_NAME));
        assert!(store.load().is_empty(), "a missing file is empty settings");
        let mut apps = BTreeMap::new();
        apps.insert("org.example.player".to_string(), quiet(0.25));
        store.save(&apps).unwrap();
        assert_eq!(store.load(), apps);
        let _ = fs::remove_dir_all(&dir);
    }
}
