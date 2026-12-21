//! The menu-bar icon and its menu, as data. A left click opens the panel
//! (`ui::panel`); a right click shows this plain menu (status, Open, Stop,
//! Quit). The icon has one variant per state, the error variant with a
//! shape of its own.

use suite_desktop_core::tray::TrayState;

use crate::core::command::Command;
use crate::core::view_model::Snapshot;

/// Which template image the menu bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayIconKind {
    Idle,
    /// Sending, receiving or both: the badged icon.
    Active,
    /// Running with a problem: the badged icon with a triangle cut-out.
    Problem,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrayVm {
    pub icon: TrayIconKind,
    pub tooltip: String,
    /// The disabled first line of the menu.
    pub status_line: String,
    pub stop_enabled: bool,
    /// The disabled Bluetooth idle line (`None`: no listener on this Mac).
    pub bt_idle_line: Option<String>,
}

/// From the cheap `(sending, receiving)` poll (window closed).
pub fn tray_from_activity(activity: (bool, bool)) -> TrayVm {
    let state = TrayState::from_activity(activity);
    TrayVm {
        icon: if state.is_active() { TrayIconKind::Active } else { TrayIconKind::Idle },
        tooltip: state.tooltip().to_owned(),
        status_line: status_line(state).to_owned(),
        stop_enabled: state.is_active(),
        bt_idle_line: None,
    }
}

/// From a full snapshot (window open): also knows about problems.
pub fn tray_from_snapshot(snapshot: &Snapshot) -> TrayVm {
    let mut vm = tray_from_activity(snapshot.activity());
    if let Some(problem) = snapshot.send_problem() {
        vm.icon = TrayIconKind::Problem;
        vm.tooltip = "Audio Suite: the phone stopped answering".to_owned();
        vm.status_line = format!("Problem: {problem}");
    } else if let Some(to) = &snapshot.ui.sender.streaming_to {
        vm.status_line = format!("Streaming to {to}");
    } else if vm.icon == TrayIconKind::Idle {
        if let Some((output, activity)) = crate::core::view_model::local_audio(snapshot) {
            vm.status_line = format!("Output: {output} · {activity}");
            vm.tooltip = format!("Audio Suite · {}", vm.status_line);
        }
    }
    vm
}

fn status_line(state: TrayState) -> &'static str {
    match state {
        TrayState::Idle => "Not sending or receiving",
        TrayState::Sending => "Sending",
        TrayState::Receiving => "Receiving",
        TrayState::Both => "Sending and receiving",
    }
}

/// One clickable menu item.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItemSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub command: Command,
    /// A native menu accelerator ("CmdOrCtrl+Q").
    pub accelerator: Option<&'static str>,
}

/// The items after the status line; a separator goes before Quit.
pub const MENU: [MenuItemSpec; 3] = [
    MenuItemSpec { id: "open", label: "Open Audio Suite", command: Command::ShowWindow, accelerator: None },
    MenuItemSpec { id: "stop", label: "Stop Sending and Receiving", command: Command::StopAll, accelerator: None },
    MenuItemSpec { id: "quit", label: "Quit Audio Suite", command: Command::Quit, accelerator: Some("CmdOrCtrl+Q") },
];

pub fn command_for_menu_id(id: &str) -> Option<Command> {
    MENU.iter().find(|item| item.id == id).map(|item| item.command.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn icon_follows_activity_and_problems() {
        assert_eq!(tray_from_activity((false, false)).icon, TrayIconKind::Idle);
        assert!(!tray_from_activity((false, false)).stop_enabled);
        assert_eq!(tray_from_activity((true, false)).icon, TrayIconKind::Active);
        assert_eq!(tray_from_activity((false, true)).tooltip, "Audio Suite: receiving");
        let mut s = rich_snapshot();
        assert_eq!(tray_from_snapshot(&s).icon, TrayIconKind::Active);
        assert_eq!(tray_from_snapshot(&s).status_line, "Streaming to Test Phone");
        s.ui.sender.link = Some("noResponse".into());
        let vm = tray_from_snapshot(&s);
        assert_eq!(vm.icon, TrayIconKind::Problem);
        assert!(vm.status_line.starts_with("Problem: "));
    }

    #[test]
    fn a_waiting_automatic_sender_is_idle() {
        use crate::core::view_model::tests::automatic_snapshot;
        let waiting = tray_from_snapshot(&automatic_snapshot(false, false));
        assert_eq!(waiting.icon, TrayIconKind::Idle);
        assert!(!waiting.stop_enabled);
        assert_eq!(waiting.status_line, "Not sending or receiving");
        assert_eq!(tray_from_snapshot(&automatic_snapshot(true, false)).icon, TrayIconKind::Active);
        assert_eq!(tray_from_snapshot(&automatic_snapshot(true, true)).icon, TrayIconKind::Idle, "paused by a phone");
    }

    #[test]
    fn menu_ids_map_to_commands() {
        assert_eq!(command_for_menu_id("open"), Some(Command::ShowWindow));
        assert_eq!(command_for_menu_id("stop"), Some(Command::StopAll));
        assert_eq!(command_for_menu_id("quit"), Some(Command::Quit));
        assert_eq!(command_for_menu_id("nope"), None);
    }
}
