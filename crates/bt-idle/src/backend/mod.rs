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
    /// Same request as [`disconnect`](Self::disconnect) with the reason. Backends that know the
    /// OS result override this; the default only knows accepted or refused.
    fn disconnect_outcome(&self, address: &str) -> DisconnectOutcome {
        if self.disconnect(address) {
            DisconnectOutcome::Success
        } else {
            DisconnectOutcome::Failed("refused or not connected".to_owned())
        }
    }
}

/// Result of one disconnect request, for logging. `Success` is the only value that counts as a
/// disconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisconnectOutcome {
    Success,
    NotFound,
    NotConnected,
    /// The OS refused or errored; the text carries the code (`IOReturn 0x...`, D-Bus error).
    Failed(String),
}

impl DisconnectOutcome {
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success)
    }
}

impl std::fmt::Display for DisconnectOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Success => f.write_str("success"),
            Self::NotFound => f.write_str("device not found among paired audio devices"),
            Self::NotConnected => f.write_str("device already disconnected"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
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

/// Hides devices whose name contains one of the fragments (case-insensitive) from the
/// controller: they are never monitored and never disconnected (`suite bt-idle --exclude`).
pub struct ExcludeByName<B> {
    inner: B,
    fragments: Vec<String>,
}

impl<B> ExcludeByName<B> {
    pub fn new(inner: B, fragments: &[String]) -> Self {
        Self { inner, fragments: fragments.iter().map(|f| f.to_lowercase()).filter(|f| !f.is_empty()).collect() }
    }

    pub fn is_excluded(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.fragments.iter().any(|f| name.contains(f))
    }
}

impl<B: BtBackend> BtBackend for ExcludeByName<B> {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.inner.connected_audio_devices().into_iter().filter(|d| !self.is_excluded(&d.name)).collect()
    }

    fn disconnect(&self, address: &str) -> bool {
        self.disconnect_outcome(address).is_success()
    }

    fn disconnect_outcome(&self, address: &str) -> DisconnectOutcome {
        let excluded = self.inner.connected_audio_devices().iter().any(|d| d.address == address && self.is_excluded(&d.name));
        if excluded {
            DisconnectOutcome::Failed("device is excluded".to_owned())
        } else {
            self.inner.disconnect_outcome(address)
        }
    }
}

/// Reports a successful disconnect without asking the OS (`--dry-run`). `on_disconnect` lets the
/// host log the would-be call.
pub struct DryRun<B, F> {
    inner: B,
    on_disconnect: F,
}

impl<B, F> DryRun<B, F> {
    pub fn new(inner: B, on_disconnect: F) -> Self {
        Self { inner, on_disconnect }
    }
}

impl<B: BtBackend, F: Fn(&str)> BtBackend for DryRun<B, F> {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.inner.connected_audio_devices()
    }

    fn disconnect(&self, address: &str) -> bool {
        (self.on_disconnect)(address);
        true
    }

    fn disconnect_outcome(&self, address: &str) -> DisconnectOutcome {
        (self.on_disconnect)(address);
        DisconnectOutcome::Success
    }
}

/// Reports the result of every real disconnect request to `on_result` (the host logs it).
pub struct LogDisconnect<B, F> {
    inner: B,
    on_result: F,
}

impl<B, F> LogDisconnect<B, F> {
    pub fn new(inner: B, on_result: F) -> Self {
        Self { inner, on_result }
    }
}

impl<B: BtBackend, F: Fn(&str, &DisconnectOutcome)> BtBackend for LogDisconnect<B, F> {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.inner.connected_audio_devices()
    }

    fn disconnect(&self, address: &str) -> bool {
        self.disconnect_outcome(address).is_success()
    }

    fn disconnect_outcome(&self, address: &str) -> DisconnectOutcome {
        let outcome = self.inner.disconnect_outcome(address);
        (self.on_result)(address, &outcome);
        outcome
    }
}

#[cfg(test)]
mod wrapper_tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        calls: RefCell<Vec<String>>,
    }

    impl BtBackend for Fake {
        fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
            vec![
                BtDeviceInfo { address: "aa".into(), name: "Sony WH-1000XM5".into(), is_connected: true },
                BtDeviceInfo { address: "bb".into(), name: "AirPods Pro".into(), is_connected: true },
            ]
        }
        fn disconnect(&self, address: &str) -> bool {
            self.calls.borrow_mut().push(address.to_owned());
            true
        }
    }

    #[test]
    fn exclude_hides_and_protects_matching_devices() {
        let b = ExcludeByName::new(Fake { calls: RefCell::new(vec![]) }, &["sony".to_owned()]);
        let names: Vec<_> = b.connected_audio_devices().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["AirPods Pro"]);
        assert!(!b.disconnect("aa"));
        assert!(b.disconnect("bb"));
        assert_eq!(*b.inner.calls.borrow(), ["bb"]);
    }

    #[test]
    fn empty_fragment_excludes_nothing() {
        let b = ExcludeByName::new(Fake { calls: RefCell::new(vec![]) }, &[String::new()]);
        assert_eq!(b.connected_audio_devices().len(), 2);
    }

    #[test]
    fn log_disconnect_reports_the_inner_outcome() {
        let seen = RefCell::new(Vec::new());
        let b = LogDisconnect::new(Fake { calls: RefCell::new(vec![]) }, |a: &str, o: &DisconnectOutcome| seen.borrow_mut().push((a.to_owned(), o.clone())));
        assert!(b.disconnect("aa"));
        assert_eq!(*seen.borrow(), [("aa".to_owned(), DisconnectOutcome::Success)]);
        assert_eq!(DisconnectOutcome::Failed("IOReturn 0x1".into()).to_string(), "failed: IOReturn 0x1");
    }

    #[test]
    fn dry_run_logs_and_never_reaches_the_inner_backend() {
        let seen = RefCell::new(Vec::new());
        let b = DryRun::new(Fake { calls: RefCell::new(vec![]) }, |a: &str| seen.borrow_mut().push(a.to_owned()));
        assert!(b.disconnect("aa"));
        assert_eq!(*seen.borrow(), ["aa"]);
        assert!(b.inner.calls.borrow().is_empty());
    }
}
