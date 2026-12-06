//! The Devices area: moving Bluetooth headphones, keyboards, trackpads and
//! mice between the user's Macs (`peer-link` through
//! `suite_desktop_core::handoff`). Its actions, their palette entries, the
//! view model both looks draw and the list-fallback rows.

use crate::core::command::{entry, Area, Command, PaletteEntry, TextPrompt};
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::Snapshot;

/// One handoff action. Computers are peer ids (hex), devices Bluetooth
/// addresses; the names are for titles only.
#[derive(Clone, Debug, PartialEq)]
pub enum HandoffAction {
    SetEnabled(bool),
    /// Shows a one-time code here for the other Mac.
    StartPairing,
    CancelPairing,
    /// Pairs with the Mac showing `code` (`None`: ask for it first).
    /// `computer`: which one, when several show a code.
    Join { code: Option<String>, computer: Option<String>, name: Option<String> },
    /// `plan`: `give` (to `computer`) or `take` (from it). `label` is the
    /// core's ("Move to …", "Bring here from …").
    Move { address: String, device: String, computer: String, plan: String, label: String },
    /// Unpairs a Mac (asks first).
    Forget { computer: String, name: String },
    /// Reads the Bluetooth device list again.
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HandoffActionKind {
    SetEnabled,
    StartPairing,
    CancelPairing,
    Join,
    Move,
    Forget,
    Refresh,
}

impl HandoffActionKind {
    pub const ALL: [HandoffActionKind; 7] = [
        HandoffActionKind::SetEnabled,
        HandoffActionKind::StartPairing,
        HandoffActionKind::CancelPairing,
        HandoffActionKind::Join,
        HandoffActionKind::Move,
        HandoffActionKind::Forget,
        HandoffActionKind::Refresh,
    ];
}

impl HandoffAction {
    pub fn kind(&self) -> HandoffActionKind {
        match self {
            HandoffAction::SetEnabled(_) => HandoffActionKind::SetEnabled,
            HandoffAction::StartPairing => HandoffActionKind::StartPairing,
            HandoffAction::CancelPairing => HandoffActionKind::CancelPairing,
            HandoffAction::Join { .. } => HandoffActionKind::Join,
            HandoffAction::Move { .. } => HandoffActionKind::Move,
            HandoffAction::Forget { .. } => HandoffActionKind::Forget,
            HandoffAction::Refresh => HandoffActionKind::Refresh,
        }
    }

    pub fn title(&self) -> String {
        match self {
            HandoffAction::SetEnabled(true) => "Move Bluetooth devices between my Macs: turn on".into(),
            HandoffAction::SetEnabled(false) => "Move Bluetooth devices between my Macs: turn off".into(),
            HandoffAction::StartPairing => "Pair a Mac or iPhone".into(),
            HandoffAction::CancelPairing => "Cancel pairing".into(),
            HandoffAction::Join { name: Some(name), .. } => format!("Pair with {name}"),
            HandoffAction::Join { .. } => "Pair with the code shown on the other Mac".into(),
            HandoffAction::Move { device, label, .. } => format!("{device}: {label}"),
            HandoffAction::Forget { name, .. } => format!("Forget {name}"),
            HandoffAction::Refresh => "Read Bluetooth devices again".into(),
        }
    }

    /// The pairing code is typed by the user: asked for before running.
    pub fn needs_text(&self) -> bool {
        self.text_prompt().is_some()
    }

    pub fn text_prompt(&self) -> Option<TextPrompt> {
        match self {
            HandoffAction::Join { code: None, name, .. } => Some(TextPrompt {
                title: match name {
                    Some(name) => format!("Pair with {name}"),
                    None => "Pair with another Mac".to_owned(),
                },
                detail: "Type the six-digit code the other Mac shows (Pair a Mac or iPhone on that Mac first).".to_owned(),
                placeholder: "123 456",
                ok: "Pair",
            }),
            _ => None,
        }
    }

    /// This action with the typed text.
    pub fn with_text(&self, text: &str) -> Option<HandoffAction> {
        match self {
            HandoffAction::Join { computer, name, .. } => {
                Some(HandoffAction::Join { code: Some(text.trim().to_owned()), computer: computer.clone(), name: name.clone() })
            }
            _ => None,
        }
    }
}

/// One Bluetooth device.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceVm {
    pub id: String,
    pub name: String,
    /// "Here", "On <Mac>", ...
    pub location: String,
    pub status: Status,
    pub busy: bool,
    pub actions: Vec<(String, Command)>,
}

/// One paired Mac.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputerVm {
    pub id: String,
    pub name: String,
    pub status: Status,
    /// "online", "connecting" or "offline", and the core's detail.
    pub detail: String,
    pub forget: Command,
}

/// The pairing code this Mac shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PairingVm {
    pub code: String,
    pub detail: String,
}

/// The Devices area.
#[derive(Clone, Debug, PartialEq)]
pub struct DevicesVm {
    pub enabled: bool,
    /// The node runs: devices, Macs and pairing show.
    pub ready: bool,
    pub status: Status,
    pub headline: String,
    pub detail: String,
    pub toggle: Command,
    pub devices: Vec<DeviceVm>,
    pub devices_note: Option<String>,
    pub computers: Vec<ComputerVm>,
    pub pairing: Option<PairingVm>,
    /// "Pair a Mac or iPhone" or "Cancel pairing".
    pub pairing_action: Option<(String, Command)>,
    /// One "type the code" action per Mac showing one (or one for any).
    pub join: Vec<(String, Command)>,
    pub refresh: Option<Command>,
    pub activity: Vec<(Status, String)>,
}

pub const IDLE: &str =
    "Headphones, Magic Keyboard, Trackpad and Mouse move to another Mac of yours in one click. Both Macs need this turned on.";

pub fn devices_vm(snapshot: &Snapshot) -> DevicesVm {
    let v = &snapshot.peers;
    let status = if v.ready {
        Status::Ok
    } else if v.enabled && v.error.is_some() {
        Status::Problem
    } else if v.enabled {
        Status::Progress
    } else {
        Status::Off
    };
    let headline = if v.status.is_empty() { if v.enabled { "Starting …".to_owned() } else { "Off".to_owned() } } else { v.status.clone() };
    let detail = v.error.clone().or_else(|| v.notice.clone()).unwrap_or_else(|| if v.ready { String::new() } else { IDLE.to_owned() });
    let devices = v
        .devices
        .iter()
        .map(|d| DeviceVm {
            id: d.address.clone(),
            name: d.name.clone(),
            location: d.location.clone(),
            status: if d.busy {
                Status::Progress
            } else if d.here {
                Status::Ok
            } else {
                Status::Off
            },
            busy: d.busy,
            actions: d
                .actions
                .iter()
                .map(|a| {
                    let command = Command::Handoff(HandoffAction::Move {
                        address: d.address.clone(),
                        device: d.name.clone(),
                        computer: a.computer.clone(),
                        plan: a.plan.to_owned(),
                        label: a.label.clone(),
                    });
                    (a.label.clone(), command)
                })
                .collect(),
        })
        .collect();
    let computers = v
        .computers
        .iter()
        .map(|c| ComputerVm {
            id: c.id.clone(),
            name: c.name.clone(),
            status: match c.state {
                "online" => Status::Ok,
                "connecting" => Status::Progress,
                _ => Status::Off,
            },
            detail: if c.detail.is_empty() { c.state.to_owned() } else { format!("{} · {}", c.state, c.detail) },
            forget: Command::Handoff(HandoffAction::Forget { computer: c.id.clone(), name: c.name.clone() }),
        })
        .collect();
    let pairing = v.pairing_code.as_ref().map(|code| PairingVm { code: code.clone(), detail: format!("Valid for {} s, one try.", v.pairing_seconds) });
    let pairing_action = v.ready.then(|| {
        if pairing.is_some() {
            ("Cancel".to_owned(), Command::Handoff(HandoffAction::CancelPairing))
        } else {
            ("Pair a Mac or iPhone".to_owned(), Command::Handoff(HandoffAction::StartPairing))
        }
    });
    let join = if !v.ready {
        Vec::new()
    } else if v.joinable.len() < 2 {
        vec![("Type the code…".to_owned(), Command::Handoff(HandoffAction::Join { code: None, computer: None, name: None }))]
    } else {
        v.joinable
            .iter()
            .map(|c| {
                let command = Command::Handoff(HandoffAction::Join { code: None, computer: Some(c.id.clone()), name: Some(c.name.clone()) });
                (format!("Type the code shown on {}…", c.name), command)
            })
            .collect()
    };
    let activity = v
        .activity
        .iter()
        .map(|a| {
            let status = match a.state {
                "ok" => Status::Ok,
                "failed" => Status::Problem,
                _ => Status::Progress,
            };
            (status, a.text.clone())
        })
        .collect();
    DevicesVm {
        enabled: v.enabled,
        ready: v.ready,
        status,
        headline,
        detail,
        toggle: Command::Handoff(HandoffAction::SetEnabled(!v.enabled)),
        devices,
        devices_note: v.devices_error.as_ref().map(|e| format!("Bluetooth: {e}")),
        computers,
        pairing,
        pairing_action,
        join,
        refresh: v.ready.then_some(Command::Handoff(HandoffAction::Refresh)),
        activity,
    }
}

/// The palette's "Devices" entries.
pub fn palette(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let vm = devices_vm(snapshot);
    out.push(
        entry(vm.toggle.clone(), "Devices", "Move Bluetooth devices between my Macs")
            .keywords(&["handoff", "bluetooth", "headphones", "keyboard", "pair"])
            .checked(vm.enabled),
    );
    if let Some((_, command)) = &vm.pairing_action {
        out.push(entry(command.clone(), "Devices", command.title()).keywords(&["pairing", "code", "mac"]));
    }
    for (label, command) in &vm.join {
        out.push(entry(command.clone(), "Devices", label.trim_end_matches('…').replace("Type the code", "Pair with the code")).keywords(&["pairing", "join", "code"]));
    }
    for device in &vm.devices {
        for (_, command) in &device.actions {
            out.push(entry(command.clone(), "Devices", command.title()).keywords(&["handoff", "bluetooth", "move", "take"]));
        }
    }
    for computer in &vm.computers {
        out.push(entry(computer.forget.clone(), "Devices", format!("Forget {}…", computer.name)).keywords(&["unpair", "remove", "mac"]));
    }
    if let Some(refresh) = &vm.refresh {
        out.push(entry(refresh.clone(), "Devices", "Read Bluetooth devices again").keywords(&["refresh", "bluetooth"]));
    }
}

/// The Devices rows of the list fallback.
pub fn fallback(snapshot: &Snapshot) -> FallbackSection {
    let vm = devices_vm(snapshot);
    let row = |id: String, status, title: String, detail: String| FallbackRow { id, area: Area::Devices, status, title, detail, actions: Vec::new() };
    let mut head = row("handoff".into(), vm.status, format!("Handoff between Macs: {}", vm.headline), vm.detail.clone());
    head.actions.push((if vm.enabled { "Turn off" } else { "Turn on" }.into(), vm.toggle.clone()));
    head.actions.extend(vm.refresh.clone().map(|c| ("Read again".to_owned(), c)));
    let mut rows = vec![head];
    if vm.ready {
        for device in &vm.devices {
            let mut r = row(format!("bt-{}", device.id), device.status, device.name.clone(), device.location.clone());
            r.actions.extend(device.actions.iter().cloned());
            rows.push(r);
        }
        if vm.devices.is_empty() {
            let text = if vm.computers.is_empty() { "Pair a Mac or iPhone to move devices." } else { "No paired Bluetooth devices." };
            rows.push(row("bt-none".into(), Status::Info, text.into(), String::new()));
        }
        if let Some(note) = &vm.devices_note {
            rows.push(row("bt-note".into(), Status::Attention, "Bluetooth devices could not be read".into(), note.clone()));
        }
        for computer in &vm.computers {
            let mut r = row(format!("mac-{}", computer.id), computer.status, computer.name.clone(), computer.detail.clone());
            r.actions.push(("Forget…".into(), computer.forget.clone()));
            rows.push(r);
        }
        let (title, detail) = match &vm.pairing {
            Some(p) => (format!("Pairing code: {}", p.code), p.detail.clone()),
            None => ("Pair a Mac or iPhone".to_owned(), "Show a code here for another Mac or an iPhone, or type the code another Mac shows.".to_owned()),
        };
        let mut pairing = row("pairing".into(), if vm.pairing.is_some() { Status::Progress } else { Status::Info }, title, detail);
        pairing.actions.extend(vm.pairing_action.clone());
        pairing.actions.extend(vm.join.iter().cloned());
        rows.push(pairing);
        for (i, (status, text)) in vm.activity.iter().enumerate() {
            rows.push(row(format!("handoff-activity-{i}"), *status, text.clone(), String::new()));
        }
    }
    FallbackSection { id: "devices", title: "Devices", rows }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn a_ready_panel_lists_devices_macs_and_pairing() {
        let vm = devices_vm(&rich_snapshot());
        assert!(vm.ready);
        assert_eq!(vm.status, Status::Ok);
        assert_eq!(vm.devices[0].actions[0].0, "Move to Test Mac (2)");
        assert_eq!(vm.computers[0].status, Status::Ok);
        assert_eq!(vm.join.len(), 1, "one Mac shows a code: one join action");
        assert_eq!(vm.pairing_action.as_ref().unwrap().0, "Pair a Mac or iPhone");
        assert_eq!(vm.activity[0].0, Status::Problem);
    }

    #[test]
    fn off_is_off_with_the_idle_text() {
        let mut s = rich_snapshot();
        s.peers = Default::default();
        let vm = devices_vm(&s);
        assert_eq!((vm.status, vm.headline.as_str(), vm.detail.as_str()), (Status::Off, "Off", IDLE));
        assert_eq!(vm.toggle, Command::Handoff(HandoffAction::SetEnabled(true)));
        assert!(vm.join.is_empty() && vm.pairing_action.is_none());
        assert_eq!(fallback(&s).rows.len(), 1);
        s.peers.enabled = true;
        s.peers.error = Some("keychain: denied".into());
        assert_eq!(devices_vm(&s).status, Status::Problem);
        assert_eq!(devices_vm(&s).detail, "keychain: denied");
    }

    #[test]
    fn the_palette_offers_every_handoff_action() {
        let mut entries = Vec::new();
        let s = rich_snapshot();
        palette(&s, &mut entries);
        let mut pairing = s.clone();
        pairing.peers.pairing_code = Some("123 456".into());
        palette(&pairing, &mut entries);
        for kind in HandoffActionKind::ALL {
            assert!(entries.iter().any(|e| matches!(&e.command, Command::Handoff(a) if a.kind() == kind)), "{kind:?} missing");
        }
    }

    #[test]
    fn several_macs_with_a_code_get_one_join_each_and_text_completes_it() {
        let mut s = rich_snapshot();
        let mut other = s.peers.joinable[0].clone();
        other.id = "bb".repeat(16);
        other.name = "Test Mac (3)".into();
        s.peers.joinable.push(other);
        let vm = devices_vm(&s);
        assert_eq!(vm.join.len(), 2);
        let Command::Handoff(join) = &vm.join[1].1 else { panic!() };
        assert!(join.needs_text());
        let typed = join.with_text(" 123 456 ").unwrap();
        assert_eq!(typed, HandoffAction::Join { code: Some("123 456".into()), computer: Some("bb".repeat(16)), name: Some("Test Mac (3)".into()) });
        assert!(!typed.needs_text());
        assert_eq!(HandoffAction::Refresh.with_text("x"), None);
    }
}
