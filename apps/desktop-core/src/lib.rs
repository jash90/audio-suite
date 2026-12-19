//! The desktop tray app without its window: what the UI shows
//! ([`model`]), the persisted settings ([`settings`]), the commands the UI
//! calls as plain functions ([`app::AppCore`]) over a trait-backed engine
//! facade ([`engine::Engine`]), and the real engine on top of
//! `bridge-engine` ([`live::LiveEngine`]).
//!
//! The Tauri shell (`apps/desktop`) only wires these to the tray, the
//! window and `invoke`; everything here is testable without audio, network
//! or a webview.

pub mod app;
pub mod app_nap;
pub mod apps;
pub mod bt_idle;
pub mod diagnostics;
pub mod driver;
pub mod engine;
pub mod handoff;
pub mod live;
pub mod login_item;
pub mod model;
pub mod peers;
pub mod permissions;
pub mod settings;
pub mod tray;
pub mod updater;

#[path = "../../cli/src/identity.rs"]
mod identity;

pub use app::{AppCore, LoginItem};
pub use engine::Engine;
pub use settings::{FileSettingsStore, Settings, SettingsStore};
