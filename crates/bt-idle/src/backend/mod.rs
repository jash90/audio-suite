//! Platform ports. The controller only sees these traits.

pub mod bluez;
pub mod notify_only;

#[cfg(target_os = "linux")]
pub mod bluez_zbus;
#[cfg(target_os = "macos")]
pub mod macos;

/// A paired Bluetooth audio device. `address` is the key used in settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BtDeviceInfo {
    pub address: String,
    pub name: String,
    pub is_connected: bool,
}

/// Bluetooth side. Port of `BluetoothManager.swift` (`connectedAudioDeviceInfos`, `disconnect`).
pub trait BtBackend {
    /// Paired audio devices that are connected right now.
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo>;
    /// Drops the connection. `true` only when a connected device was found and the OS accepted
    /// the request (the Swift `kIOReturnSuccess` rule).
    fn disconnect(&self, address: &str) -> bool;
}

/// Port of `AppRunningMonitor.isAnyRunning`: whitelist of apps that suppress the timer.
pub trait AppMonitor {
    fn is_any_running(&self, ids: &[String]) -> bool;
}

/// A monitor that never sees a whitelisted app (platforms without a process list yet).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoApps;

impl AppMonitor for NoApps {
    fn is_any_running(&self, _ids: &[String]) -> bool {
        false
    }
}

/// Port of `NotificationManager` as the controller uses it.
pub trait Notifier {
    /// "Disconnecting in `grace_seconds`" with a cancel action. The host calls
    /// `IdleController::cancel_pending_disconnect` when the user taps cancel.
    fn send_pre_disconnect(&self, device_names: &[String], grace_seconds: f64, with_sound: bool);
    fn clear_pending(&self);
}
