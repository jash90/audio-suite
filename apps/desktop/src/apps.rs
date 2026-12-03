//! The tray's "Apps" section: per-app volume, mute and EQ (`app-audio`). Its own managed
//! state and commands, independent of the sender/receiver core: the tray's "Stop Sending and
//! Receiving" leaves it alone, quitting releases it.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use app_audio::{AppAudio, AppsView, FileAppSettingsStore};
use tauri::{AppHandle, Manager, State};

pub struct AppsState(Mutex<AppAudio>);

fn lock(state: &AppsState) -> MutexGuard<'_, AppAudio> {
    state.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts the stage; its settings live next to the tray's (`app-audio.json`).
pub fn manage(app: &AppHandle, settings_file: &Path) {
    let audio = AppAudio::start(FileAppSettingsStore::beside(settings_file));
    app.manage(AppsState(Mutex::new(audio)));
}

/// Releases every tap (quit, exit). Safe to call more than once.
pub fn shutdown(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppsState>() {
        lock(&state).shutdown();
    }
}

type Reply = Result<AppsView, String>;

#[tauri::command(async)]
pub fn get_apps(state: State<'_, AppsState>) -> Reply {
    Ok(lock(&state).view())
}

#[tauri::command(async)]
pub fn set_app_volume(state: State<'_, AppsState>, key: String, volume: f32) -> Reply {
    lock(&state).set_volume(&key, volume)
}

#[tauri::command(async)]
pub fn set_app_muted(state: State<'_, AppsState>, key: String, muted: bool) -> Reply {
    lock(&state).set_muted(&key, muted)
}

#[tauri::command(async)]
pub fn set_app_preset(state: State<'_, AppsState>, key: String, preset: String) -> Reply {
    lock(&state).set_preset(&key, &preset)
}

#[tauri::command(async)]
pub fn reset_app(state: State<'_, AppsState>, key: String) -> Reply {
    lock(&state).reset(&key)
}

#[tauri::command(async)]
pub fn retry_apps(state: State<'_, AppsState>) -> Reply {
    lock(&state).retry()
}
