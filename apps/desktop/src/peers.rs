//! The "Devices" tab's commands: handing Bluetooth devices over between
//! the user's Macs. All logic is in [`PeerPanel`]; each command forwards
//! off the main thread (pairing and moving block for seconds).

use std::sync::Arc;

use suite_desktop_core::handoff::{system_discovery, system_setup, DiscoveryFn, PanelOptions, PeerPanel, PeersView, SetupFn};
use tauri::State;

type Reply = Result<PeersView, String>;

/// The panel with the real keychain, IOBluetooth and Bonjour.
/// `AUDIO_SUITE_PEER_DRY_RUN=1` keeps every device where it is (writes are
/// only logged), for trying the protocol between two Macs safely.
pub fn panel(settings_path: Option<&std::path::Path>) -> PeerPanel {
    let dry_run = std::env::var_os("AUDIO_SUITE_PEER_DRY_RUN").is_some_and(|v| v == "1");
    let setup: Arc<SetupFn> = Arc::new(move || system_setup(dry_run));
    let discovery: Arc<DiscoveryFn> = Arc::new(system_discovery);
    let config = settings_path.map(PeerPanel::config_path_near);
    PeerPanel::new(config, setup, discovery, PanelOptions::default())
}

#[tauri::command(async)]
pub fn peer_state(panel: State<'_, PeerPanel>) -> Reply {
    Ok(panel.view())
}

#[tauri::command(async)]
pub fn peer_set_enabled(panel: State<'_, PeerPanel>, enabled: bool) -> Reply {
    panel.set_enabled(enabled)
}

#[tauri::command(async)]
pub fn peer_start_pairing(panel: State<'_, PeerPanel>) -> Reply {
    panel.start_pairing()
}

#[tauri::command(async)]
pub fn peer_cancel_pairing(panel: State<'_, PeerPanel>) -> Reply {
    panel.cancel_pairing()
}

#[tauri::command(async)]
pub fn peer_join(panel: State<'_, PeerPanel>, code: String, computer: Option<String>) -> Reply {
    panel.join(&code, computer.as_deref())
}

#[tauri::command(async)]
pub fn peer_move(panel: State<'_, PeerPanel>, address: String, computer: String, plan: String) -> Reply {
    panel.move_device(&address, &computer, &plan)
}

#[tauri::command(async)]
pub fn peer_forget(panel: State<'_, PeerPanel>, computer: String) -> Reply {
    panel.forget(&computer)
}

#[tauri::command(async)]
pub fn peer_refresh(panel: State<'_, PeerPanel>) -> Reply {
    panel.refresh()
}
