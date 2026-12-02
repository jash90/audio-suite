//! Settings that survive a restart, as JSON in the app's config directory
//! (`<config dir>/audio-suite/desktop.json`, next to the CLI's identity
//! files, so the app and `suite` share one source id and receiver id).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use bridge_proto::quality::StreamQuality;
use serde::{Deserialize, Serialize};

use crate::model::{latency_name, parse_latency};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Capture device (`None`: the default input).
    pub sender_device: Option<String>,
    /// [`StreamQuality`] raw value, a LAN choice.
    pub quality: String,
    pub sender_volume: f32,
    /// Receiver service to stream to (`None`: automatic / the phone picks).
    pub receiver: Option<String>,
    /// The Mac played here last.
    pub source_mac: Option<String>,
    pub receiver_volume: f32,
    /// `low`, `balanced` or `safe`.
    pub latency: String,
    /// Off by default; the app changes the login item only when toggled.
    pub launch_at_login: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sender_device: None,
            quality: StreamQuality::default().raw_value().to_owned(),
            sender_volume: 1.0,
            receiver: None,
            source_mac: None,
            receiver_volume: 1.0,
            latency: latency_name(bridge_core::JitterLatencyMode::Balanced).to_owned(),
            launch_at_login: false,
        }
    }
}

impl Settings {
    /// Replaces values a hand-edited or older file got wrong.
    pub fn sanitized(mut self) -> Self {
        let defaults = Settings::default();
        if self.quality().is_none() {
            self.quality = defaults.quality.clone();
        }
        if parse_latency(&self.latency).is_none() {
            self.latency = defaults.latency.clone();
        }
        for volume in [&mut self.sender_volume, &mut self.receiver_volume] {
            *volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        }
        for name in [&mut self.sender_device, &mut self.receiver, &mut self.source_mac] {
            if name.as_deref().is_some_and(|n| n.trim().is_empty()) {
                *name = None;
            }
        }
        self
    }

    pub fn quality(&self) -> Option<StreamQuality> {
        StreamQuality::from_raw_value(&self.quality).filter(|q| StreamQuality::LAN_CHOICES.contains(q))
    }
}

pub trait SettingsStore: Send {
    fn load(&self) -> Settings;
    fn save(&self, settings: &Settings) -> io::Result<()>;
}

/// JSON file; a missing or unreadable file gives the defaults.
pub struct FileSettingsStore {
    path: PathBuf,
}

impl FileSettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `<config dir>/audio-suite/desktop.json` (`None`: no config dir).
    pub fn default_path() -> Option<PathBuf> {
        crate::identity::config_dir().map(|dir| dir.join("desktop.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SettingsStore for FileSettingsStore {
    fn load(&self) -> Settings {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
            .unwrap_or_default()
            .sanitized()
    }

    fn save(&self, settings: &Settings) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(settings).map_err(io::Error::other)?;
        // Write then rename, so a crash never leaves half a file.
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, text)?;
        fs::rename(&temporary, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("suite-desktop-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_saved_file_loads_back() {
        let dir = temp_dir("roundtrip");
        let store = FileSettingsStore::new(dir.join("nested").join("desktop.json"));
        assert_eq!(store.load(), Settings::default(), "missing file: defaults");
        let settings = Settings {
            sender_device: Some("Studio Interface".into()),
            quality: "pcm".into(),
            sender_volume: 0.5,
            receiver: Some("Phone ABCD".into()),
            source_mac: Some("Desk".into()),
            receiver_volume: 0.25,
            latency: "low".into(),
            launch_at_login: true,
        };
        store.save(&settings).unwrap();
        assert_eq!(store.load(), settings);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_or_partial_file_gives_sane_values() {
        let dir = temp_dir("broken");
        fs::create_dir_all(&dir).unwrap();
        let store = FileSettingsStore::new(dir.join("desktop.json"));
        fs::write(store.path(), "{ not json").unwrap();
        assert_eq!(store.load(), Settings::default());
        fs::write(store.path(), r#"{"quality":"mp3","senderVolume":7,"latency":"fast","receiver":"  "}"#).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.quality, Settings::default().quality);
        assert_eq!(loaded.sender_volume, 1.0);
        assert_eq!(loaded.latency, "balanced");
        assert_eq!(loaded.receiver, None);
        assert!(!loaded.launch_at_login, "off unless the user turned it on");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_at_login_is_off_by_default() {
        assert!(!Settings::default().launch_at_login);
    }
}
