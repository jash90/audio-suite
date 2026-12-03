//! The audio driver commands. They never touch the app core's lock: an
//! install waits on the administrator prompt, which must not freeze the
//! window's polls or the tray's Stop and Quit. One action at a time.

use std::sync::Mutex;

use suite_desktop_core::driver::{DriverManager, DriverView};
use tauri::State;

/// Serializes install and remove (one administrator prompt at a time).
#[derive(Default)]
pub struct DriverLock(Mutex<()>);

#[tauri::command(async)]
pub fn get_driver() -> DriverView {
    DriverManager::system().status()
}

#[tauri::command(async)]
pub fn install_driver(lock: State<'_, DriverLock>) -> Result<DriverView, String> {
    let _guard = lock.0.lock().unwrap_or_else(|e| e.into_inner());
    DriverManager::system().install()
}

#[tauri::command(async)]
pub fn remove_driver(lock: State<'_, DriverLock>) -> Result<DriverView, String> {
    let _guard = lock.0.lock().unwrap_or_else(|e| e.into_inner());
    DriverManager::system().remove()
}
