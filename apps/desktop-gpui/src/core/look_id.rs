//! Which look the window uses, and where that choice is kept.
//!
//! A look is a whole view layer (layout and interaction model) over the same
//! state, commands and palette. The ids are stable strings, so a saved
//! choice survives new looks being added; an unknown id falls back to the
//! default look.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::window_place::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LookId {
    /// Standard: grouped sidebar, the stream's state on top, ⌘K-first.
    #[default]
    CommandCentre,
    /// One scrolling list of sections; the accessible fallback and the
    /// proof that a second look reuses the same layers.
    PlainList,
    /// W2: a 19-inch rack of hardware units with drawn knobs and meters.
    Rack,
}

impl LookId {
    pub const ALL: [LookId; 3] = [LookId::CommandCentre, LookId::PlainList, LookId::Rack];

    /// The id written to the settings file.
    pub fn key(self) -> &'static str {
        match self {
            LookId::CommandCentre => "command-centre",
            LookId::PlainList => "plain-list",
            LookId::Rack => "rack",
        }
    }

    pub fn from_key(key: &str) -> Option<LookId> {
        LookId::ALL.into_iter().find(|look| look.key() == key)
    }

    pub fn name(self) -> &'static str {
        match self {
            LookId::CommandCentre => "Standard",
            LookId::PlainList => "Plain list",
            LookId::Rack => "Rack",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            LookId::CommandCentre => "A sidebar of areas in groups, the stream's state on top; ⌘K for everything.",
            LookId::PlainList => "Everything in one list, top to bottom.",
            LookId::Rack => "Hardware units in a rack: knobs, meters and displays.",
        }
    }
}

/// The window's own settings, beside the shared `desktop.json`
/// (`desktop-gpui.json`): the shared file belongs to `suite-desktop-core`,
/// which the Tauri app also reads, so the GPUI-only choices stay out of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowSettings {
    /// [`LookId::key`]; `None` or unknown: the default look.
    pub look: Option<String>,
    /// Where the window was last, per look ([`LookId::key`]).
    pub windows: BTreeMap<String, Rect>,
}

impl WindowSettings {
    pub fn look(&self) -> LookId {
        self.look.as_deref().and_then(LookId::from_key).unwrap_or_default()
    }
}

/// Where [`WindowSettings`] live. `None` path: kept in memory only (demo
/// runs and tests never write the user's files).
#[derive(Clone, Debug)]
pub struct WindowSettingsStore {
    path: Option<PathBuf>,
}

impl WindowSettingsStore {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self { path: Some(path.into()) }
    }

    pub fn memory() -> Self {
        Self { path: None }
    }

    /// `desktop-gpui.json` in the same directory as `settings_file`.
    pub fn beside(settings_file: &Path) -> Self {
        let dir = settings_file.parent().map(Path::to_path_buf).unwrap_or_default();
        Self::file(dir.join("desktop-gpui.json"))
    }

    pub fn load(&self) -> WindowSettings {
        let Some(path) = &self.path else { return WindowSettings::default() };
        fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    /// Reads the file, changes it with `change` and writes it back, so the
    /// look choice and the window places never overwrite each other.
    pub fn update(&self, change: impl FnOnce(&mut WindowSettings)) -> io::Result<()> {
        let mut settings = self.load();
        change(&mut settings);
        self.save(&settings)
    }

    pub fn save(&self, settings: &WindowSettings) -> io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(settings).map_err(io::Error::other)?;
        fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_unknown_falls_back() {
        for look in LookId::ALL {
            assert_eq!(LookId::from_key(look.key()), Some(look));
        }
        let settings = WindowSettings { windows: BTreeMap::new(), look: Some("orbit-map".into()) };
        assert_eq!(settings.look(), LookId::CommandCentre);
        assert_eq!(WindowSettings::default().look(), LookId::CommandCentre);
    }

    #[test]
    fn the_choice_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("suite-gpui-look-{}", std::process::id()));
        let store = WindowSettingsStore::beside(&dir.join("desktop.json"));
        store.save(&WindowSettings { windows: BTreeMap::new(), look: Some(LookId::PlainList.key().into()) }).unwrap();
        assert_eq!(store.load().look(), LookId::PlainList);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn look_and_window_places_do_not_overwrite_each_other() {
        let dir = std::env::temp_dir().join(format!("suite-gpui-window-{}", std::process::id()));
        let store = WindowSettingsStore::beside(&dir.join("desktop.json"));
        let place = Rect::new(40.0, 60.0, 900.0, 600.0);
        store.update(|s| {
            s.windows.insert(LookId::PlainList.key().into(), place);
        })
        .unwrap();
        store.update(|s| s.look = Some(LookId::PlainList.key().into())).unwrap();
        let again = WindowSettingsStore::beside(&dir.join("desktop.json")).load();
        assert_eq!(again.look(), LookId::PlainList);
        assert_eq!(again.windows.get("plain-list"), Some(&place));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_store_never_writes() {
        let store = WindowSettingsStore::memory();
        store.save(&WindowSettings { windows: BTreeMap::new(), look: Some("plain-list".into()) }).unwrap();
        assert_eq!(store.load(), WindowSettings::default());
    }
}
