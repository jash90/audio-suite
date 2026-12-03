//! A privacy permission that keeps the stream from working (Local Network,
//! System Audio Recording), as `suite-desktop-core::permissions` detects
//! it: one view model for the banner, the palette, the list row and the
//! feed line.

use crate::core::command::Command;
use crate::core::status::Status;
use crate::core::view_model::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionVm {
    /// A problem when it surely blocks (Local Network); attention when it
    /// may be a false alarm (silence from a bridge an app holds open).
    pub status: Status,
    pub title: String,
    pub detail: String,
    /// Opens the System Settings pane that fixes it.
    pub command: Command,
}

pub const OPEN_SETTINGS: &str = "Open System Settings";

pub fn permission_vm(snapshot: &Snapshot) -> Option<PermissionVm> {
    snapshot
        .ui
        .sender
        .permission
        .as_ref()
        .map(|p| PermissionVm {
            status: if p.kind == "recording" {
                Status::Attention
            } else {
                Status::Problem
            },
            title: p.title.clone(),
            detail: p.detail.clone(),
            command: Command::OpenSystemSettings(p.settings_url.clone()),
        })
}

/// Only System Settings panes may be opened this way.
pub fn is_settings_url(url: &str) -> bool {
    url.starts_with("x-apple.systempreferences:")
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    /// Sending, but Local Network access is off.
    pub fn permission_snapshot() -> Snapshot {
        let mut s = rich_snapshot();
        s.ui.sender.permission = Some(suite_desktop_core::permissions::local_network_view());
        s
    }

    #[test]
    fn the_permission_opens_its_settings_pane() {
        assert_eq!(permission_vm(&rich_snapshot()), None);
        let vm = permission_vm(&permission_snapshot()).unwrap();
        assert_eq!(vm.title, "Local Network access is off");
        assert_eq!(vm.status, Status::Problem);
        let mut s = rich_snapshot();
        s.ui.sender.permission = Some(suite_desktop_core::permissions::recording_view());
        assert_eq!(
            permission_vm(&s).unwrap().status,
            Status::Attention,
            "it may be a false alarm"
        );
        let Command::OpenSystemSettings(url) = vm.command else {
            panic!()
        };
        assert!(is_settings_url(&url));
        assert!(!is_settings_url("https://example.com"));
    }
}
