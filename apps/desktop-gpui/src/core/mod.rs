//! Layer 1: look-independent and GPUI-free. The desktop-core facade
//! ([`backend`]), the command registry ([`command`]), the keyboard map
//! ([`keymap`]), the view models ([`view_model`]), the activity feed
//! ([`activity`]), the tray model ([`tray_model`]) and the look choice
//! ([`look_id`]). Everything here is unit-tested without a window.

pub mod activity;
pub mod apps_area;
pub mod backend;
pub mod command;
pub mod demo;
pub mod demo_services;
pub mod devices_area;
pub mod fallback;
#[cfg(test)]
pub mod fixtures;
pub mod keymap;
pub mod listen;
pub mod look_id;
pub mod mic_meter;
pub mod network;
pub mod permission;
pub mod now_playing;
pub mod services;
pub mod settings_area;
pub mod status;
pub mod telemetry;
pub mod tray_model;
pub mod view_model;
pub mod window_place;
