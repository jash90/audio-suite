//! The tray's "Apps" section: per-app volume, mute and EQ. The state holder
//! is [`AppsPanel`] in `suite-desktop-core` (shared with the native window);
//! each command here only forwards. "Stop Sending and Receiving" leaves it
//! alone, quitting releases it.

use std::path::Path;

use suite_desktop_core::apps::{AppsPanel, AppsView};
use tauri::{AppHandle, Manager, State};

pub struct AppsState(AppsPanel);

/// Starts the stage; its settings live next to the tray's (`app-audio.json`).
pub fn manage(app: &AppHandle, settings_file: &Path) {
    app.manage(AppsState(AppsPanel::start(settings_file)));
}

/// Releases every tap (quit, exit). Safe to call more than once.
pub fn shutdown(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppsState>() {
        state.0.shutdown();
    }
}

type Reply = Result<AppsView, String>;

#[tauri::command(async)]
pub fn get_apps(state: State<'_, AppsState>) -> Reply {
    Ok(state.0.view())
}

#[tauri::command(async)]
pub fn set_app_volume(state: State<'_, AppsState>, key: String, volume: f32) -> Reply {
    state.0.set_volume(&key, volume)
}

#[tauri::command(async)]
pub fn set_app_muted(state: State<'_, AppsState>, key: String, muted: bool) -> Reply {
    state.0.set_muted(&key, muted)
}

#[tauri::command(async)]
pub fn set_app_preset(state: State<'_, AppsState>, key: String, preset: String) -> Reply {
    state.0.set_preset(&key, &preset)
}

#[tauri::command(async)]
pub fn reset_app(state: State<'_, AppsState>, key: String) -> Reply {
    state.0.reset(&key)
}

#[tauri::command(async)]
pub fn retry_apps(state: State<'_, AppsState>) -> Reply {
    state.0.retry()
}
