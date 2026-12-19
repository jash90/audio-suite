//! The Settings area beyond the driver: launch at login, the latency a
//! receiver starts with, "Disconnect idle Bluetooth headphones" (with its
//! status line, which the menu-bar menu shows too), logs and updates. Its
//! actions, palette entries, view model and list-fallback rows.

use crate::core::command::{entry, Area, Command, PaletteEntry};
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::{OptionVm, Snapshot};
use suite_desktop_core::updater::UpdateState;

#[derive(Clone, Debug, PartialEq)]
pub enum PreferenceAction {
    SetLaunchAtLogin(bool),
    /// System Settings > General > Login Items, where macOS asks the user
    /// to allow the login item.
    OpenLoginItems,
    /// A latency raw value (`low`, `balanced`, `safe`).
    SetLatency(String),
    /// The idle disconnect on or off, after `minutes` (1 ..= 240).
    SetBtIdle { enabled: bool, minutes: f64 },
    /// "Detailed logs": every step of the suite in the log file.
    SetDiagnosticLogs(bool),
    /// A ZIP of the logs in the Downloads folder, shown in Finder.
    ExportLogs,
    /// Looks for a newer Audio Suite on GitHub now.
    CheckForUpdates,
    /// Downloads, checks and installs the newer version, then restarts.
    InstallUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreferenceActionKind {
    SetLaunchAtLogin,
    OpenLoginItems,
    SetLatency,
    SetBtIdle,
    SetDiagnosticLogs,
    ExportLogs,
    CheckForUpdates,
    InstallUpdate,
}

impl PreferenceActionKind {
    pub const ALL: [PreferenceActionKind; 8] = [
        PreferenceActionKind::SetLaunchAtLogin,
        PreferenceActionKind::OpenLoginItems,
        PreferenceActionKind::SetLatency,
        PreferenceActionKind::SetBtIdle,
        PreferenceActionKind::SetDiagnosticLogs,
        PreferenceActionKind::ExportLogs,
        PreferenceActionKind::CheckForUpdates,
        PreferenceActionKind::InstallUpdate,
    ];
}

fn minutes_text(minutes: f64) -> String {
    format!("{} min", minutes.round())
}

impl PreferenceAction {
    pub fn kind(&self) -> PreferenceActionKind {
        match self {
            PreferenceAction::SetLaunchAtLogin(_) => PreferenceActionKind::SetLaunchAtLogin,
            PreferenceAction::OpenLoginItems => PreferenceActionKind::OpenLoginItems,
            PreferenceAction::SetLatency(_) => PreferenceActionKind::SetLatency,
            PreferenceAction::SetBtIdle { .. } => PreferenceActionKind::SetBtIdle,
            PreferenceAction::SetDiagnosticLogs(_) => PreferenceActionKind::SetDiagnosticLogs,
            PreferenceAction::ExportLogs => PreferenceActionKind::ExportLogs,
            PreferenceAction::CheckForUpdates => PreferenceActionKind::CheckForUpdates,
            PreferenceAction::InstallUpdate => PreferenceActionKind::InstallUpdate,
        }
    }

    pub fn title(&self) -> String {
        match self {
            PreferenceAction::SetLaunchAtLogin(true) => "Launch at login: turn on".into(),
            PreferenceAction::SetLaunchAtLogin(false) => "Launch at login: turn off".into(),
            PreferenceAction::OpenLoginItems => OPEN_LOGIN_ITEMS.into(),
            PreferenceAction::SetLatency(raw) => format!("Latency: {raw}"),
            PreferenceAction::SetBtIdle { enabled: false, .. } => "Disconnect idle Bluetooth headphones: turn off".into(),
            PreferenceAction::SetBtIdle { enabled: true, minutes } => {
                format!("Disconnect idle Bluetooth headphones after {}", minutes_text(*minutes))
            }
            PreferenceAction::SetDiagnosticLogs(true) => "Detailed logs: turn on".into(),
            PreferenceAction::SetDiagnosticLogs(false) => "Detailed logs: turn off".into(),
            PreferenceAction::ExportLogs => EXPORT_LOGS.into(),
            PreferenceAction::CheckForUpdates => CHECK_FOR_UPDATES.into(),
            PreferenceAction::InstallUpdate => "Update Audio Suite".into(),
        }
    }
}

pub const OPEN_LOGIN_ITEMS: &str = "Open Login Items";
pub const CHECK_FOR_UPDATES: &str = "Check for updates";
pub const EXPORT_LOGS: &str = "Export logs…";
pub const DIAGNOSTIC_LOGS_NOTE: &str = "Every step goes to ~/Library/Logs/Audio Suite; Export logs zips them for a bug report.";

/// The line while macOS waits for the user to allow the login item.
pub const LOGIN_APPROVAL_TITLE: &str = "Launch at login waits for your approval";
pub const LOGIN_APPROVAL_DETAIL: &str =
    "Allow Audio Suite in System Settings > General > Login Items. It then starts in the menu bar at every login.";

/// The idle times the palette and the plain list offer (the saved one is
/// added when it is none of them).
pub const BT_IDLE_STEPS: [f64; 5] = [5.0, 10.0, 15.0, 30.0, 60.0];

/// "Disconnect idle Bluetooth headphones".
#[derive(Clone, Debug, PartialEq)]
pub struct BtIdleVm {
    pub enabled: bool,
    pub minutes: f64,
    pub status: Status,
    /// The status line (the menu-bar menu shows the same).
    pub line: String,
    pub error: Option<String>,
    pub toggle: Command,
    /// One per idle time; choosing one also turns the disconnect on.
    pub times: Vec<OptionVm>,
}

/// The Settings area (the driver card has its own view model).
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsVm {
    /// This app's login item is registered (allowed or not).
    pub launch_at_login: bool,
    pub login_toggle: Command,
    /// macOS waits for the user to allow the login item.
    pub login_needs_approval: bool,
    /// Opens System Settings > General > Login Items.
    pub open_login_items: Command,
    /// The latency a receiver starts with.
    pub latencies: Vec<OptionVm>,
    /// `None` where this Mac has no idle listener.
    pub bt_idle: Option<BtIdleVm>,
    /// "Detailed logs".
    pub diagnostic_logs: bool,
    pub logs_toggle: Command,
    pub export_logs: Command,
    /// `None`: this build does not update itself (the demo, a dev run).
    pub update: Option<UpdateVm>,
}

/// The update line: what is installed, what is waiting, and its key.
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateVm {
    pub status: Status,
    pub line: String,
    /// "Update" while a newer version waits, "Check now" otherwise;
    /// `None` while a check or an install runs.
    pub action: Option<(String, Command)>,
    /// A newer version is waiting.
    pub available: bool,
}

pub fn update_vm(snapshot: &Snapshot) -> Option<UpdateVm> {
    let u = &snapshot.update;
    if !u.supported {
        return None;
    }
    let check = Some(("Check now".to_owned(), Command::Preference(PreferenceAction::CheckForUpdates)));
    let (status, line, action) = match &u.state {
        UpdateState::Unknown => (Status::Info, format!("Audio Suite {}", u.current), check),
        UpdateState::Checking => (Status::Progress, "Checking for updates…".to_owned(), None),
        UpdateState::UpToDate => (Status::Ok, format!("Audio Suite {} is up to date", u.current), check),
        UpdateState::Available(r) => (
            Status::Attention,
            format!("Audio Suite {} is available (this Mac has {})", r.version, u.current),
            Some(("Update".to_owned(), Command::Preference(PreferenceAction::InstallUpdate))),
        ),
        UpdateState::Installing(v) => (Status::Progress, format!("Downloading and checking {v}…"), None),
        UpdateState::Restarting(v) => (Status::Progress, format!("Restarting with {v}…"), None),
        UpdateState::CheckFailed(e) => (Status::Info, format!("Audio Suite {} · could not check: {e}", u.current), check),
        UpdateState::Failed(e) => (Status::Problem, format!("The update did not install: {e}"), check),
    };
    Some(UpdateVm { status, line, action, available: matches!(u.state, UpdateState::Available(_)) })
}

pub const LATENCY_NOTE: &str = "For playing another Mac's stream here.";

pub fn settings_vm(snapshot: &Snapshot) -> SettingsVm {
    let ui = &snapshot.ui;
    let login = ui.settings.launch_at_login;
    let latencies = ui
        .latencies
        .iter()
        .map(|c| OptionVm {
            label: c.label.clone(),
            note: None,
            selected: ui.settings.latency == c.value,
            command: Command::Preference(PreferenceAction::SetLatency(c.value.clone())),
        })
        .collect();
    let b = &ui.bluetooth_idle;
    let bt_idle = b.supported.then(|| {
        let mut steps = BT_IDLE_STEPS.to_vec();
        if !steps.iter().any(|m| (m - b.minutes).abs() < 0.5) {
            steps.push(b.minutes);
            steps.sort_by(f64::total_cmp);
        }
        BtIdleVm {
            enabled: b.enabled,
            minutes: b.minutes,
            status: if b.error.is_some() {
                Status::Problem
            } else if b.enabled {
                Status::Ok
            } else {
                Status::Off
            },
            line: b.status.clone(),
            error: b.error.clone(),
            toggle: Command::Preference(PreferenceAction::SetBtIdle { enabled: !b.enabled, minutes: b.minutes }),
            times: steps
                .into_iter()
                .map(|minutes| OptionVm {
                    label: minutes_text(minutes),
                    note: None,
                    selected: (minutes - b.minutes).abs() < 0.5,
                    command: Command::Preference(PreferenceAction::SetBtIdle { enabled: true, minutes }),
                })
                .collect(),
        }
    });
    SettingsVm {
        launch_at_login: login,
        login_toggle: Command::Preference(PreferenceAction::SetLaunchAtLogin(!login)),
        login_needs_approval: ui.login_needs_approval,
        open_login_items: Command::Preference(PreferenceAction::OpenLoginItems),
        latencies,
        bt_idle,
        diagnostic_logs: ui.settings.diagnostic_logs,
        logs_toggle: Command::Preference(PreferenceAction::SetDiagnosticLogs(!ui.settings.diagnostic_logs)),
        export_logs: Command::Preference(PreferenceAction::ExportLogs),
        update: update_vm(snapshot),
    }
}

/// The palette's "Settings" entries.
pub fn palette(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let vm = settings_vm(snapshot);
    out.push(entry(vm.login_toggle.clone(), "Settings", "Launch at login").keywords(&["startup", "login item", "autostart"]).checked(vm.launch_at_login));
    out.push(entry(vm.open_login_items.clone(), "Settings", OPEN_LOGIN_ITEMS).keywords(&["startup", "login item", "allow", "approve", "background"]));
    for option in &vm.latencies {
        out.push(
            entry(option.command.clone(), "Settings", format!("Latency: {}", option.label))
                .keywords(&["listen", "buffer", "delay", "jitter"])
                .checked(option.selected),
        );
    }
    out.push(entry(vm.logs_toggle.clone(), "Settings", "Detailed logs").keywords(&["log", "diagnostics", "debug", "bug report"]).checked(vm.diagnostic_logs));
    out.push(entry(vm.export_logs.clone(), "Settings", EXPORT_LOGS).keywords(&["log", "diagnostics", "zip", "bug report", "send"]));
    if let Some(update) = &vm.update {
        out.push(entry(Command::Preference(PreferenceAction::CheckForUpdates), "Settings", CHECK_FOR_UPDATES).keywords(&["update", "upgrade", "new version", "release"]));
        if update.available {
            out.push(entry(Command::Preference(PreferenceAction::InstallUpdate), "Settings", "Update Audio Suite").keywords(&["update", "upgrade", "install", "new version"]));
        }
    }
    if let Some(bt) = &vm.bt_idle {
        out.push(
            entry(bt.toggle.clone(), "Settings", "Disconnect idle Bluetooth headphones")
                .keywords(&["bluetooth", "idle", "headphones", "battery"])
                .checked(bt.enabled),
        );
        for time in &bt.times {
            out.push(
                entry(time.command.clone(), "Settings", format!("Disconnect idle Bluetooth headphones after {}", time.label))
                    .keywords(&["bluetooth", "idle", "minutes", "timeout"])
                    .checked(bt.enabled && time.selected),
            );
        }
    }
}

/// The Settings rows of the list fallback (after the driver row).
pub fn fallback(snapshot: &Snapshot, change: &(String, Command)) -> FallbackSection {
    let vm = settings_vm(snapshot);
    let row = |id: &str, status, title: String, detail: String| FallbackRow { id: id.into(), area: Area::Settings, status, title, detail, actions: Vec::new() };
    let mut login = if vm.login_needs_approval {
        row("login", Status::Attention, LOGIN_APPROVAL_TITLE.into(), LOGIN_APPROVAL_DETAIL.into())
    } else {
        row("login", Status::Info, format!("Launch at login: {}", if vm.launch_at_login { "on" } else { "off" }), String::new())
    };
    login.actions.push((if vm.launch_at_login { "Turn off" } else { "Turn on" }.into(), vm.login_toggle.clone()));
    if vm.login_needs_approval {
        login.actions.push((OPEN_LOGIN_ITEMS.into(), vm.open_login_items.clone()));
    }
    let latency = vm.latencies.iter().find(|l| l.selected).map(|l| l.label.clone()).unwrap_or_default();
    let mut latency = row("latency", Status::Info, format!("Latency: {latency}"), LATENCY_NOTE.into());
    latency.actions.push(change.clone());
    let mut logs = row("logs", Status::Info, format!("Detailed logs: {}", if vm.diagnostic_logs { "on" } else { "off" }), DIAGNOSTIC_LOGS_NOTE.into());
    logs.actions.push((if vm.diagnostic_logs { "Turn off" } else { "Turn on" }.into(), vm.logs_toggle.clone()));
    logs.actions.push((EXPORT_LOGS.into(), vm.export_logs.clone()));
    let mut rows = vec![login, latency, logs];
    if let Some(update) = &vm.update {
        let mut r = row("update", update.status, update.line.clone(), String::new());
        r.actions.extend(update.action.clone());
        rows.push(r);
    }
    if let Some(bt) = &vm.bt_idle {
        let title = if bt.enabled {
            format!("Disconnect idle Bluetooth headphones after {}", minutes_text(bt.minutes))
        } else {
            "Disconnect idle Bluetooth headphones: off".to_owned()
        };
        let detail = match &bt.error {
            Some(error) if !bt.line.contains(error.as_str()) => format!("{} · {error}", bt.line),
            _ => bt.line.clone(),
        };
        let mut r = row("bt-idle", bt.status, title, detail);
        r.actions.push((if bt.enabled { "Turn off" } else { "Turn on" }.into(), bt.toggle.clone()));
        r.actions.push(change.clone());
        rows.push(r);
    }
    FallbackSection { id: "settings", title: "Settings", rows }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;
    use suite_desktop_core::updater::{Release, UpdateView, Version};

    /// `snapshot` in the app (it updates itself) with 0.4.0 waiting.
    pub(crate) fn with_update(mut snapshot: Snapshot) -> Snapshot {
        snapshot.update = UpdateView {
            current: "0.3.1".into(),
            supported: true,
            state: UpdateState::Available(Release {
                version: Version(0, 4, 0),
                page: "https://example.test/release".into(),
                zip_url: "https://example.test/a.zip".into(),
                sha_url: "https://example.test/a.zip.sha256".into(),
            }),
        };
        snapshot
    }

    #[test]
    fn the_update_line_says_what_waits_and_offers_its_key() {
        assert_eq!(update_vm(&rich_snapshot()), None, "a build without updates shows no line");
        let vm = update_vm(&with_update(rich_snapshot())).expect("a line");
        assert!(vm.available && vm.status == Status::Attention);
        assert!(vm.line.contains("0.4.0") && vm.line.contains("0.3.1"), "{}", vm.line);
        assert_eq!(vm.action, Some(("Update".into(), Command::Preference(PreferenceAction::InstallUpdate))));
        let mut s = with_update(rich_snapshot());
        s.update.state = UpdateState::Checking;
        assert_eq!(update_vm(&s).unwrap().action, None, "no key while a check runs");
        s.update.state = UpdateState::CheckFailed("offline".into());
        let vm = update_vm(&s).unwrap();
        assert_eq!(vm.status, Status::Info, "offline is no alarm");
        assert_eq!(vm.action.unwrap().1, Command::Preference(PreferenceAction::CheckForUpdates));
    }

    #[test]
    fn login_latency_and_bt_idle_follow_the_state() {
        let vm = settings_vm(&rich_snapshot());
        assert!(!vm.launch_at_login);
        assert_eq!(vm.login_toggle, Command::Preference(PreferenceAction::SetLaunchAtLogin(true)));
        assert_eq!(vm.latencies.iter().filter(|l| l.selected).count(), 1);
        let bt = vm.bt_idle.expect("supported in the fixture");
        assert_eq!(bt.status, Status::Ok);
        assert_eq!(bt.toggle, Command::Preference(PreferenceAction::SetBtIdle { enabled: false, minutes: 10.0 }));
        assert_eq!(bt.times.iter().filter(|t| t.selected).count(), 1);
    }

    #[test]
    fn an_odd_saved_time_is_offered_too_and_errors_show() {
        let mut s = rich_snapshot();
        s.ui.bluetooth_idle.minutes = 7.0;
        s.ui.bluetooth_idle.error = Some("Bluetooth is off".into());
        let bt = settings_vm(&s).bt_idle.unwrap();
        assert_eq!(bt.times.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["5 min", "7 min", "10 min", "15 min", "30 min", "60 min"]);
        assert_eq!(bt.status, Status::Problem);
        let row = fallback(&s, &("Change".into(), Command::OpenPalette)).rows.into_iter().find(|r| r.id == "bt-idle").unwrap();
        assert!(row.detail.contains("Bluetooth is off"));
    }

    #[test]
    fn without_a_listener_there_is_no_bt_idle_row() {
        let mut s = rich_snapshot();
        s.ui.bluetooth_idle.supported = false;
        assert!(settings_vm(&s).bt_idle.is_none());
        assert!(fallback(&s, &("Change".into(), Command::OpenPalette)).rows.iter().all(|r| r.id != "bt-idle"));
    }

    #[test]
    fn a_login_item_waiting_for_approval_offers_login_items() {
        let mut s = rich_snapshot();
        let change = ("Change".to_owned(), Command::OpenPalette);
        let row = |s: &Snapshot| fallback(s, &change).rows.into_iter().find(|r| r.id == "login").unwrap();
        assert_eq!(row(&s).status, Status::Info);
        assert_eq!(row(&s).actions.len(), 1, "only the switch while nothing waits");
        s.ui.settings.launch_at_login = true;
        s.ui.login_needs_approval = true;
        let vm = settings_vm(&s);
        assert!(vm.launch_at_login && vm.login_needs_approval);
        assert_eq!(vm.login_toggle, Command::Preference(PreferenceAction::SetLaunchAtLogin(false)), "turning it off withdraws it");
        let r = row(&s);
        assert_eq!((r.status, r.title.as_str()), (Status::Attention, LOGIN_APPROVAL_TITLE));
        assert_eq!(r.actions[1], (OPEN_LOGIN_ITEMS.to_owned(), Command::Preference(PreferenceAction::OpenLoginItems)));
    }

    #[test]
    fn the_palette_offers_every_preference() {
        let mut entries = Vec::new();
        palette(&with_update(rich_snapshot()), &mut entries);
        for kind in PreferenceActionKind::ALL {
            assert!(entries.iter().any(|e| matches!(&e.command, Command::Preference(a) if a.kind() == kind)), "{kind:?} missing");
        }
    }
}
