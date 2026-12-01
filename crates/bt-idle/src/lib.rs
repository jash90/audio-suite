//! `bt-idle`: disconnect idle Bluetooth headphones after N minutes of output silence.
//!
//! Port of the user's own `bt-audio-idle-disconnect` (Swift, pinned at 9d89ad2). Layout:
//!
//! - [`settings`]: `GlobalSettings` (timeouts, grace window, per-device exceptions).
//! - [`playback`]: [`PlaybackDetector`] (confirm window, `AudioMonitor.swift`) and
//!   [`SilenceCounter`] (level-based "is the output busy" for platforms without a flag).
//! - [`controller`]: [`IdleController`], the timer state machine (`IdleController.swift`),
//!   driven by an injected `audio_io::Clock` and `tick()`; no threads, no timers.
//! - [`backend`]: the ports ([`BtBackend`], [`AppMonitor`], [`Notifier`]) and the macOS
//!   (`IOBluetoothDevice closeConnection`), Linux (BlueZ `Device1.Disconnect`) and Windows
//!   (notification only) implementations.

pub mod backend;
pub mod controller;
pub mod playback;
pub mod settings;

pub use backend::{AppMonitor, BtBackend, BtDeviceInfo, NoApps, Notifier};
pub use controller::IdleController;
pub use playback::{PlaybackDetector, SilenceCounter};
pub use settings::{AppRule, DeviceSettings, GlobalSettings};
