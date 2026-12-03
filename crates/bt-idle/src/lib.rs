//! `bt-idle`: disconnect idle Bluetooth headphones after N minutes of output silence.
//!
//! Port of the user's own `bt-audio-idle-disconnect` (Swift, pinned at 9d89ad2). Layout:
//!
//! - [`settings`]: `GlobalSettings` (timeouts, grace window, per-device exceptions).
//! - [`playback`]: [`PlaybackDetector`] (confirm window, `AudioMonitor.swift`) and
//!   [`SilenceCounter`] (level-based "is the output busy" for platforms without a flag).
//! - [`controller`]: [`IdleController`], the timer state machine (`IdleController.swift`),
//!   driven by an injected `audio_io::Clock` and `tick()`; no threads, no timers.
//! - `macos_input` (macOS only): CoreAudio "running somewhere" listeners on the Bluetooth
//!   output devices, mapped to IOBluetooth addresses.
//! - [`status`]: [`IdleStatus`], what a host shows about the countdown.
//! - `host` (macOS only): the listener loop (CoreAudio events, polling, controller ticks) that
//!   `suite bt-idle` and the tray app both run.
//! - [`backend`]: the ports ([`BtBackend`], [`AppMonitor`], [`Notifier`]) and the macOS
//!   (`IOBluetoothDevice closeConnection`), Linux (BlueZ `Device1.Disconnect`) and Windows
//!   (notification only) implementations.

pub mod backend;
pub mod controller;
#[cfg(target_os = "macos")]
pub mod host;
#[cfg(target_os = "macos")]
pub mod macos_input;
pub mod playback;
pub mod settings;
pub mod status;

pub use backend::{AppMonitor, BtBackend, BtDeviceInfo, DisconnectOutcome, DryRun, ExcludeByName, LogDisconnect, NoApps, Notifier};
pub use controller::IdleController;
pub use playback::{PlaybackDetector, SilenceCounter};
pub use settings::{AppRule, DeviceSettings, GlobalSettings};
pub use status::{IdlePhase, IdleStatus};
