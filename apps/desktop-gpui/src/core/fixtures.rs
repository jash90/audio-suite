//! Test fixtures for the areas beyond Stream: an app with an EQ, an app a
//! headset output refused, a paired Mac with a device to move, a Mac
//! showing a pairing code, Bluetooth idle on, something playing. Placeholder
//! names and documentation-range addresses only (public repository).

use suite_desktop_core::apps::{AppRow, AppsView, PresetOption};
use suite_desktop_core::handoff::{ActionView, ActivityView, ComputerChoice, ComputerView, DeviceView, PeersView};
use suite_desktop_core::model::NowPlayingView;

use crate::core::view_model::Snapshot;

pub const PLAYER_KEY: &str = "com.example.player";
pub const HEADPHONES: &str = "00:00:5e:00:53:02";

pub fn peer_id(byte: &str) -> String {
    byte.repeat(16)
}

pub fn apps_view() -> AppsView {
    let presets = suite_desktop_core::apps::EqPreset::ALL.iter().map(|p| PresetOption { id: p.id(), label: p.label() }).collect();
    AppsView {
        supported: true,
        notice: Some("Audio Suite needs the System Audio Recording permission.".into()),
        needs_retry: true,
        apps: vec![
            AppRow {
                key: PLAYER_KEY.into(),
                name: "Test Player".into(),
                volume: 0.6,
                muted: false,
                preset: suite_desktop_core::apps::EqPreset::ALL[1].id(),
                playing: true,
                processing: true,
                error: None,
            },
            AppRow {
                key: "com.example.call".into(),
                name: "Test Call".into(),
                volume: 1.0,
                muted: false,
                preset: "flat",
                playing: true,
                processing: false,
                error: Some("The output is a headset (1 input stream): not processed.".into()),
            },
        ],
        presets,
    }
}

pub fn peers_view() -> PeersView {
    PeersView {
        enabled: true,
        ready: true,
        status: "Ready as \"Test Mac (1)\"".into(),
        this_computer: Some("Test Mac (1)".into()),
        pairing_code: None,
        pairing_seconds: 0,
        joinable: vec![ComputerChoice { id: peer_id("cc"), name: "Test Mac (3)".into() }],
        computers: vec![ComputerView { id: peer_id("aa"), name: "Test Mac (2)".into(), state: "online", detail: String::new() }],
        devices: vec![DeviceView {
            address: HEADPHONES.into(),
            name: "Test Headphones".into(),
            kind: "audio",
            here: true,
            location: "Here".into(),
            busy: false,
            actions: vec![ActionView { label: "Move to Test Mac (2)".into(), computer: peer_id("aa"), plan: "give" }],
        }],
        devices_error: None,
        activity: vec![ActivityView { text: "Test Keyboard from Test Mac (2): it did not come over".into(), state: "failed" }],
        phone_activity: vec![],
        notice: None,
        error: None,
    }
}

/// Fills the areas of `s` (called by `rich_snapshot`).
pub fn areas(s: &mut Snapshot) {
    s.apps = apps_view();
    s.peers = peers_view();
    s.ui.bluetooth_idle.supported = true;
    s.ui.bluetooth_idle.enabled = true;
    s.ui.bluetooth_idle.minutes = 10.0;
    s.ui.bluetooth_idle.status = "Test Headphones disconnects in 9 min".into();
    s.ui.media.forwarding = Some(true);
    s.ui.media.now_playing = Some(NowPlayingView {
        title: "Test Track".into(),
        artist: Some("Test Artist".into()),
        app: Some("Player".into()),
        playing: true,
        artwork_key: Some("art-1".into()),
    });
}
