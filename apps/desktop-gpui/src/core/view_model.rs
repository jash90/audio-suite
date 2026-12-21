//! View models: what a look shows, as plain values built from the
//! `suite-desktop-core` state. No GPUI types; every look renders from these,
//! so two looks cannot disagree about a label or a status.

use suite_desktop_core::apps::AppsView;
use suite_desktop_core::driver::{DriverState, DriverView};
use suite_desktop_core::handoff::PeersView;
use suite_desktop_core::model::{latency_choices, quality_choices, UiState};
use suite_desktop_core::updater::UpdateView;
use suite_desktop_core::Settings;

use crate::core::command::{receiver_names, selected_device, Command};
use crate::core::status::Status;

/// Everything the window knows at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub ui: UiState,
    pub driver: DriverView,
    /// Per-app volume and EQ (its own lock in the backend).
    pub apps: AppsView,
    /// Handoff between Macs (its own lock in the backend).
    pub peers: PeersView,
    /// Updates of the app itself (its own lock in the backend).
    pub update: UpdateView,
}

impl Snapshot {
    /// Before the first poll answers: nothing runs, nothing found.
    pub fn empty() -> Self {
        Snapshot {
            ui: UiState {
                sender: Default::default(),
                internet: Default::default(),
                media: Default::default(),
                bluetooth_idle: Default::default(),
                receiver: Default::default(),
                settings: Settings::default(),
                capture_devices: Vec::new(),
                system_sound: None,
                qualities: quality_choices(),
                latencies: latency_choices(),
                save_error: None,
                login_needs_approval: false,
                mic: Default::default(),
            },
            driver: DriverView {
                state: DriverState::Unsupported,
                installed: None,
                bundled: None,
                can_install: false,
                can_remove: false,
            },
            apps: AppsView::default(),
            peers: PeersView::default(),
            update: UpdateView::default(),
        }
    }

    /// Sending as `AppCore::activity` counts it: in automatic mode the
    /// sender runs all the time and sends only while the Mac's output is
    /// the bridge (and no phone paused it); otherwise it sends while it runs.
    pub fn sending(&self) -> bool {
        let sender = &self.ui.sender;
        match &sender.follow {
            Some(follow) => sender.streaming_to.is_some() || (follow.output_is_ours && !follow.released),
            None => sender.running,
        }
    }

    /// `(sending, receiving)`, as the tray shows it.
    pub fn activity(&self) -> (bool, bool) {
        (self.sending(), self.ui.receiver.running)
    }

    /// What stops the stream: Stop in manual mode, "Switch back" in
    /// automatic mode (a manual Stop is refused there).
    pub fn stop_command(&self) -> Command {
        if self.ui.sender.follow.is_some() {
            Command::SwitchBackOutput
        } else {
            Command::StopSending
        }
    }

    /// The phone stopped answering, or the sender reported a problem.
    pub fn send_problem(&self) -> Option<String> {
        let sender = &self.ui.sender;
        if !sender.running {
            return None;
        }
        if let Some(warning) = &sender.warning {
            return Some(warning.clone());
        }
        (sender.link.as_deref() == Some("noResponse"))
            .then(|| "The phone stopped answering. Is Audio Suite open on the phone?".to_owned())
    }
}

/// Where the stats log goes and when a change takes effect (shown by every
/// look next to the switch).
pub const STATS_LOG_HINT: &str = "Writes sender-stats.jsonl and sender-events.jsonl in ~/Library/Application Support/audio-suite/logs. \
It is read when the sender starts: in manual mode at the next Start sending, in automatic mode when the app starts.";

/// "Looking for receivers" / "1 receiver found" / "3 receivers found".
pub fn receivers_label(count: usize) -> String {
    match count {
        0 => "Looking for receivers".to_owned(),
        1 => "1 receiver found".to_owned(),
        n => format!("{n} receivers found"),
    }
}

/// One choice of a picker (device, receiver, quality).
#[derive(Clone, Debug, PartialEq)]
pub struct OptionVm {
    pub label: String,
    /// A hint after the label ("recommended", "input").
    pub note: Option<&'static str>,
    pub selected: bool,
    /// What choosing it runs.
    pub command: Command,
}

/// The phone mic ("Talk through iPhone").
#[derive(Clone, Debug, PartialEq)]
pub struct MicVm {
    pub status: Status,
    /// "Mic: off", "Mic: <phone> sending", ...
    pub text: String,
    /// Why the mic does not reach calls (a failed feed, a missing driver).
    pub note: Option<String>,
}

/// Automatic mode: the sender follows the Mac's default output.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomaticVm {
    /// "Output: iPhone (Mac Audio Bridge)".
    pub output_line: String,
    pub output_is_ours: bool,
    /// Another Mac took the phone, or an output switch failed.
    pub note: Option<String>,
    /// "Resume streaming to iPhone" applies.
    pub can_resume: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatLine {
    pub label: &'static str,
    pub value: String,
}

/// The Send area.
#[derive(Clone, Debug, PartialEq)]
pub struct SendVm {
    pub running: bool,
    /// Audio goes out now, in manual or automatic mode (the tray's count).
    pub sending: bool,
    pub status: Status,
    pub headline: String,
    pub detail: String,
    /// The primary button: "Start sending" / "Stop sending", or in
    /// automatic mode "Use iPhone as output" / "Switch back to …".
    pub toggle_label: String,
    /// What the primary button runs (⌘↩ runs `ToggleSending`, which the
    /// backend maps to the same action).
    pub toggle_command: Command,
    /// `false` when the primary action cannot run (automatic mode without
    /// the driver).
    pub toggle_enabled: bool,
    /// Automatic mode runs (`None`: manual mode).
    pub automatic: Option<AutomaticVm>,
    /// The automatic-mode switch applies on this Mac.
    pub follow_supported: bool,
    /// The automatic-mode setting.
    pub follow_on: bool,
    /// Automatic mode is on but cannot run: why.
    pub follow_note: Option<String>,
    pub problem: Option<String>,
    /// "Send from": the default input and the inputs, then the outputs
    /// (captured as they play), from `output_start` on. One flat list, so
    /// one keyboard index walks both groups.
    pub devices: Vec<OptionVm>,
    /// Index of the first output in `devices` (`devices.len()`: none).
    pub output_start: usize,
    pub device_note: &'static str,
    pub receivers: Vec<OptionVm>,
    pub qualities: Vec<OptionVm>,
    /// 0 ..= 100.
    pub volume_percent: u8,
    pub muted: bool,
    /// Mute lasts for the session: only while sending.
    pub can_mute: bool,
    pub media_control: bool,
    /// The stats log setting (read at the next start).
    pub stats_log: bool,
    pub media_note: Option<String>,
    /// "Talk through iPhone"; `None` without a mic system (no sender, or
    /// not macOS).
    pub mic: Option<MicVm>,
    pub stats: Vec<StatLine>,
    /// Shown when the settings file could not be written.
    pub save_error: Option<String>,
}

/// This Mac's output and input, as System Settings > Sound shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundVm {
    pub outputs: Vec<OptionVm>,
    pub inputs: Vec<OptionVm>,
    /// The output's volume, 0 ..= 100 (`None`: no volume control there).
    pub volume_percent: Option<u8>,
}

/// `None` where the system devices are not known (not macOS).
pub fn sound_vm(snapshot: &Snapshot) -> Option<SoundVm> {
    let sound = snapshot.ui.system_sound.as_ref()?;
    let options = |input: bool| {
        sound
            .devices(input)
            .iter()
            .map(|d| OptionVm {
                label: d.name.clone(),
                note: None,
                selected: sound.selected(input) == Some(d.uid.as_str()),
                command: Command::SetSystemDevice { input, uid: d.uid.clone(), name: d.name.clone() },
            })
            .collect()
    };
    let volume_percent = sound.output_volume.map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8);
    Some(SoundVm { outputs: options(false), inputs: options(true), volume_percent })
}

/// A running output can be muted or carry silence. Processing alone
/// does not mean that an application is currently playing.
pub(crate) fn app_activity(apps: &AppsView) -> String {
    let mut active = apps.apps.iter().filter(|app| app.playing);
    match active.next() {
        Some(app) => match active.count() {
            0 => format!("Active: {}{}", app.name, if app.muted { " (muted)" } else { "" }),
            more => format!("{} active apps", more + 1),
        },
        None if !apps.supported || apps.notice.is_some() => "Activity unavailable".to_owned(),
        None => "No active apps".to_owned(),
    }
}

pub(crate) fn local_audio(snapshot: &Snapshot) -> Option<(&str, String)> {
    let output = snapshot.ui.system_sound.as_ref()?.selected_name(false)?;
    Some((output, app_activity(&snapshot.apps)))
}

/// Keep the default output separate from the sender source. An input
/// stream does not redirect the Mac's apps to the phone.
pub(crate) struct RouteVm {
    pub has_output: bool,
    pub volume_percent: Option<u8>,
    pub output: String,
    pub activity: String,
    pub source: String,
    pub receiver: String,
    pub connected: bool,
    pub local: bool,
    pub input: bool,
}

pub(crate) fn route_vm(snapshot: &Snapshot, send: &SendVm) -> RouteVm {
    let sender = &snapshot.ui.sender;
    let sound = snapshot.ui.system_sound.as_ref();
    let output = sound.and_then(|s| s.selected_name(false));
    let bridge = sender.follow.as_ref().is_some_and(|f| f.output_is_ours)
        || snapshot.ui.capture_devices.iter().any(|d| d.bridge && Some(d.label()) == output);
    let selected = send.devices.iter().position(|d| d.selected);
    let input = sender.follow.is_none() && selected.is_some_and(|i| i < send.output_start);
    let source = if sender.running && !input {
        sender.device.clone()
    } else {
        selected.map(|i| send.devices[i].label.clone()).unwrap_or_else(|| sender.device.clone())
    };
    RouteVm {
        has_output: output.is_some(),
        volume_percent: sound.and_then(|s| s.output_volume).map(|v| (v.clamp(0., 1.) * 100.).round() as u8),
        output: output.unwrap_or("Output unknown").to_owned(),
        activity: app_activity(&snapshot.apps),
        source,
        receiver: sender.streaming_to.clone().or_else(|| sender.selected_receiver.clone()).unwrap_or_else(|| "Automatic".into()),
        connected: sender.streaming_to.is_some() && send.problem.is_none(),
        local: output.is_some() && !bridge && !snapshot.sending() && !snapshot.ui.receiver.running
            && matches!(send.status, Status::Off),
        input,
    }
}

pub fn send_vm(snapshot: &Snapshot) -> SendVm {
    let ui = &snapshot.ui;
    let sender = &ui.sender;
    let problem = snapshot.send_problem();
    let follow = sender.follow.as_ref().filter(|_| sender.streaming_to.is_none());
    let (status, headline, detail) = if let Some(f) = follow {
        // Automatic mode, not streaming: why.
        if !f.driver_installed {
            (Status::Problem, "Audio driver missing".to_owned(), "Install it; streaming starts once iPhone (Mac Audio Bridge) is the output.".to_owned())
        } else if f.released {
            let headline = match &f.used_by {
                Some(mac) => format!("Paused: iPhone used by {mac}"),
                None => "Paused by the phone".to_owned(),
            };
            (Status::Attention, headline, "Resume streaming to iPhone to play there again.".to_owned())
        } else if !f.output_is_ours {
            (
                Status::Off,
                "Waiting: select iPhone (Mac Audio Bridge) as output".to_owned(),
                "Use iPhone as output, or pick it in the Sound menu. A phone's Connect switches it too.".to_owned(),
            )
        } else {
            let detail = if sender.receivers.is_empty() {
                "Looking for phones: open Audio Suite on the phone (same Wi-Fi)."
            } else {
                "Waiting: pick a receiver or press Connect on the phone."
            };
            (Status::Progress, format!("Sending as {}", sender.name), detail.to_owned())
        }
    } else if !sender.running {
        let source = if selected_device(snapshot).is_none() {
            ui.system_sound.as_ref().and_then(|s| s.selected_name(true)).unwrap_or("Default input")
        } else {
            &sender.device
        };
        let detail = if snapshot.driver.state == DriverState::Missing {
            format!("Stream source: {source}. Install the driver to send system audio.")
        } else {
            format!("Start sends audio from {source}.")
        };
        let headline = ui.system_sound.as_ref().and_then(|s| s.selected_name(false))
            .map_or_else(|| "Not sending".to_owned(), |name| format!("Mac output: {name}"));
        (Status::Off, headline, detail)
    } else if problem.is_some() {
        (Status::Problem, "Sending, with a problem".to_owned(), format!("{} · {}", sender.device, link_label(sender.link.as_deref())))
    } else if let Some(to) = &sender.streaming_to {
        let playing = if sender.audio_playing { "audio playing" } else { "silent" };
        (Status::Ok, format!("Streaming to {to}"), format!("{} · {playing}", sender.device))
    } else {
        (Status::Progress, "Waiting for a phone".to_owned(), format!("{} · open Audio Suite on the phone", sender.device))
    };

    let chosen = selected_device(snapshot);
    // The default input by name, so it never reads as a device of its own.
    let default_input = ui.system_sound.as_ref().and_then(|s| s.selected_name(true));
    let mut devices = vec![OptionVm {
        label: default_input.map_or_else(|| "Default input".to_owned(), |name| format!("Default input: {name}")),
        note: Some("follows System Settings"),
        selected: chosen.is_none(),
        command: Command::SetSendDevice(None),
    }];
    // An output pick of a two-way device shows under "Outputs" by its name.
    let device_option = |device: &suite_desktop_core::model::CaptureDevice| OptionVm {
        label: device.label().to_owned(),
        note: device.bridge.then_some("recommended"),
        selected: chosen.as_deref() == Some(device.name.as_str()),
        command: Command::SetSendDevice(Some(device.name.clone())),
    };
    let is_input = |d: &&suite_desktop_core::model::CaptureDevice| d.kind == suite_desktop_core::model::DeviceKind::Input;
    // The bridge first in its group: it is the usual pick.
    let mut inputs: Vec<_> = ui.capture_devices.iter().filter(is_input).collect();
    inputs.sort_by_key(|d| !d.bridge);
    let mut outputs: Vec<_> = ui.capture_devices.iter().filter(|d| !is_input(d)).collect();
    outputs.sort_by_key(|d| !d.bridge);
    devices.extend(inputs.into_iter().map(device_option));
    let output_start = devices.len();
    devices.extend(outputs.into_iter().map(device_option));

    let mut receivers = vec![OptionVm {
        label: "Automatic".to_owned(),
        note: Some("the phone decides"),
        selected: sender.selected_receiver.is_none(),
        command: Command::SelectReceiver(None),
    }];
    for name in receiver_names(snapshot) {
        let visible = sender.receivers.contains(&name);
        receivers.push(OptionVm {
            selected: sender.selected_receiver.as_deref() == Some(name.as_str()),
            note: (!visible && sender.running).then_some("not found now"),
            command: Command::SelectReceiver(Some(name.clone())),
            label: name,
        });
    }

    let qualities = ui
        .qualities
        .iter()
        .map(|q| OptionVm {
            label: q.label.clone(),
            note: None,
            selected: sender.quality == q.value,
            command: Command::SetQuality(q.value.clone()),
        })
        .collect();

    let stats = if sender.running {
        vec![
            StatLine { label: "Phones", value: if sender.phones.is_empty() { "none".into() } else { sender.phones.join(", ") } },
            StatLine { label: "Link", value: link_label(sender.link.as_deref()).to_owned() },
            StatLine { label: "Receivers", value: receivers_label(sender.receivers.len()) },
            StatLine { label: "Tap", value: format!("{:.0} frames/s", sender.tap_frames_per_second) },
            StatLine {
                label: "Packets",
                value: format!("{:.0}/s · {:.1} kB/s", sender.packets_per_second, sender.kilobytes_per_second),
            },
            StatLine {
                label: "Data",
                value: format!("{:.1} MB · ≈ {:.0} MB/h", sender.session_megabytes, sender.megabytes_per_hour),
            },
        ]
    } else {
        Vec::new()
    };

    let (toggle_label, toggle_command, toggle_enabled) = match &sender.follow {
        Some(f) if f.output_is_ours => {
            let back = f.previous_output.clone().unwrap_or_else(|| "built-in output".into());
            (format!("Switch back to {back}"), Command::SwitchBackOutput, true)
        }
        Some(f) => ("Use iPhone as output".to_owned(), Command::UseIphoneOutput, f.driver_installed),
        None if sender.running => ("Stop sending".to_owned(), Command::StopSending, true),
        None => ("Start sending".to_owned(), Command::StartSending, true),
    };
    let automatic = sender.follow.as_ref().map(|f| AutomaticVm {
        output_line: format!("Output: {}", f.output_name.clone().unwrap_or_else(|| "none".into())),
        output_is_ours: f.output_is_ours,
        note: f.used_by.as_ref().map(|mac| format!("iPhone used by {mac}")).or_else(|| f.problem.clone()),
        can_resume: f.output_is_ours && f.released,
    });
    SendVm {
        running: sender.running,
        sending: snapshot.sending(),
        status,
        headline,
        detail,
        toggle_label,
        toggle_command,
        toggle_enabled,
        automatic,
        follow_supported: sender.follow_supported,
        follow_on: ui.settings.follow_output,
        follow_note: sender.follow_note.clone(),
        problem,
        devices,
        output_start,
        device_note: "An output is captured as it plays (macOS asks for the System Audio Recording permission once).",
        receivers,
        qualities,
        volume_percent: (sender.volume.clamp(0.0, 1.0) * 100.0).round() as u8,
        muted: sender.muted,
        can_mute: sender.running,
        media_control: ui.media.enabled,
        stats_log: ui.settings.stats_log,
        media_note: ui.media.note.clone(),
        mic: ui.mic.available.then(|| {
            let status = match ui.mic.tone.as_str() {
                "live" => Status::Ok,
                "waiting" => Status::Progress,
                "muted" => Status::Attention,
                "error" => Status::Problem,
                _ => Status::Off,
            };
            MicVm { status, text: ui.mic.text.clone(), note: ui.mic.note.clone() }
        }),
        stats,
        save_error: ui.save_error.clone(),
    }
}

pub fn link_label(link: Option<&str>) -> &'static str {
    match link {
        Some("connecting") => "connecting",
        Some("alive") => "alive",
        Some("idle") => "idle",
        Some("noResponse") => "no answer",
        _ => "-",
    }
}

/// The audio driver card.
#[derive(Clone, Debug, PartialEq)]
pub struct DriverVm {
    pub status: Status,
    pub headline: String,
    pub detail: String,
    /// Status bar text.
    pub short: String,
    pub primary: Option<(String, Command)>,
    pub secondary: Option<(String, Command)>,
}

/// The driver card of a snapshot.
pub fn driver_vm_for(snapshot: &Snapshot) -> DriverVm {
    driver_vm(&snapshot.driver)
}

pub fn driver_vm(driver: &DriverView) -> DriverVm {
    const ADMIN: &str = "Asks for an administrator password; sound stops for a few seconds while Core Audio restarts.";
    let installed = driver.installed.clone().unwrap_or_else(|| "unknown".into());
    let (status, headline, detail, short) = match driver.state {
        DriverState::Unsupported => (Status::Off, "No audio driver on this system".to_owned(), String::new(), "n/a".to_owned()),
        DriverState::NotBundled => (
            Status::Info,
            match &driver.installed {
                Some(v) => format!("Audio driver {v}"),
                None => "Audio driver not installed".to_owned(),
            },
            "This build carries no driver to install; use a release build.".to_owned(),
            driver.installed.clone().unwrap_or_else(|| "none".into()),
        ),
        DriverState::Missing => (
            Status::Problem,
            "Audio driver not installed".to_owned(),
            format!("Needed for the \"iPhone (Mac Audio Bridge)\" output. {ADMIN}"),
            "Missing".to_owned(),
        ),
        DriverState::Outdated => (
            Status::Attention,
            match &driver.bundled {
                Some(b) => format!("Audio driver update: {installed} → {b}"),
                None => "Audio driver update available".to_owned(),
            },
            ADMIN.to_owned(),
            "Update".to_owned(),
        ),
        DriverState::Current => (Status::Ok, format!("Audio driver {installed}"), String::new(), installed.clone()),
    };
    let primary = driver.can_install.then(|| {
        let label = if driver.state == DriverState::Outdated { "Update" } else { "Install" };
        (label.to_owned(), Command::InstallDriver)
    });
    let secondary = driver.can_remove.then(|| ("Remove".to_owned(), Command::RemoveDriver));
    DriverVm { status, headline, detail, short, primary, secondary }
}

/// One item of the status bar.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusItem {
    pub label: &'static str,
    pub value: String,
    pub status: Option<Status>,
}

/// The status bar: the state in words, then the live numbers the core has.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusBarVm {
    pub items: Vec<StatusItem>,
    pub live: Vec<StatusItem>,
}

pub fn status_bar_vm(snapshot: &Snapshot) -> StatusBarVm {
    let ui = &snapshot.ui;
    let sender = &ui.sender;
    let send_value = if !sender.running {
        "Off"
    } else if snapshot.send_problem().is_some() {
        "Problem"
    } else if sender.streaming_to.is_some() {
        "Sending"
    } else {
        "Waiting"
    };
    let send_status = if !sender.running {
        Status::Off
    } else if snapshot.send_problem().is_some() {
        Status::Problem
    } else if sender.streaming_to.is_some() {
        Status::Ok
    } else {
        Status::Progress
    };
    let receiver = &ui.receiver;
    let (listen_value, listen_status) = if !receiver.running {
        ("Off", Status::Off)
    } else if receiver.receiving {
        ("Playing", Status::Ok)
    } else {
        ("Connecting", Status::Progress)
    };
    let tailscale_status = match ui.internet.tailscale.as_str() {
        "on" => Status::Ok,
        "notRunning" | "notInstalled" => Status::Attention,
        _ => Status::Off,
    };
    let tailscale_value = match ui.internet.tailscale.as_str() {
        "on" => "Tailscale on",
        "notRunning" | "notInstalled" => "Wi-Fi only",
        _ => "Tailscale …",
    };
    let driver = driver_vm(&snapshot.driver);
    let items = vec![
        StatusItem { label: "Send", value: send_value.into(), status: Some(send_status) },
        StatusItem { label: "Listen", value: listen_value.into(), status: Some(listen_status) },
        StatusItem { label: "Path", value: ui.internet.path_label.clone().unwrap_or_else(|| "-".into()), status: None },
        StatusItem { label: "Network", value: tailscale_value.into(), status: Some(tailscale_status) },
        StatusItem { label: "Driver", value: driver.short, status: Some(driver.status) },
    ];
    let live = if sender.running {
        vec![
            StatusItem { label: "Bitrate", value: format!("{:.0} kbit/s", sender.kilobytes_per_second * 8.0), status: None },
            StatusItem { label: "Packets", value: format!("{:.0} pkt/s", sender.packets_per_second), status: None },
            StatusItem { label: "Data", value: format!("{:.1} MB", sender.session_megabytes), status: None },
        ]
    } else {
        Vec::new()
    };
    StatusBarVm { items, live }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use suite_desktop_core::model::{CaptureDevice, DeviceKind};

    /// A sender running to a phone, two capture devices, the bridge among
    /// them, an installed driver that can be updated.
    pub fn rich_snapshot() -> Snapshot {
        let mut s = Snapshot::empty();
        s.ui.capture_devices = vec![
            CaptureDevice { name: "Built-in Microphone".into(), kind: DeviceKind::Input, bridge: false },
            CaptureDevice { name: "iPhone (Mac Audio Bridge)".into(), kind: DeviceKind::Output, bridge: true },
        ];
        s.ui.sender.running = true;
        s.ui.sender.device = "iPhone (Mac Audio Bridge)".into();
        s.ui.sender.streaming_to = Some("Test Phone".into());
        s.ui.sender.link = Some("alive".into());
        s.ui.sender.receivers = vec!["Test Phone".into()];
        s.ui.sender.phones = vec!["Test Phone".into()];
        s.ui.sender.quality = s.ui.qualities[0].value.clone();
        s.ui.sender.volume = 0.8;
        s.ui.sender.packets_per_second = 50.0;
        s.ui.sender.kilobytes_per_second = 24.0;
        s.ui.sender.session_megabytes = 12.5;
        s.ui.sender.megabytes_per_hour = 86.4;
        s.ui.internet.tailscale = "on".into();
        s.ui.media.enabled = true;
        s.driver = DriverView {
            state: DriverState::Outdated,
            installed: Some("1.0".into()),
            bundled: Some("1.1".into()),
            can_install: true,
            can_remove: true,
        };
        crate::core::fixtures::areas(&mut s);
        s
    }

    /// Automatic mode running: the output is the bridge (`ours`) or not,
    /// a phone released this Mac (`released`).
    pub fn automatic_snapshot(ours: bool, released: bool) -> Snapshot {
        let mut s = rich_snapshot();
        s.ui.sender.streaming_to = None;
        s.ui.sender.name = "Test Mac (1)".into();
        s.ui.sender.follow_supported = true;
        s.ui.settings.follow_output = true;
        s.ui.sender.follow = Some(suite_desktop_core::model::FollowView {
            driver_installed: true,
            output_is_ours: ours,
            output_name: Some(if ours { "iPhone (Mac Audio Bridge)".into() } else { "Built-in Speakers".into() }),
            previous_output: Some("Built-in Speakers".into()),
            released,
            used_by: released.then(|| "Test Mac (2)".into()),
            problem: None,
        });
        s
    }

    #[test]
    fn live_stats_show_the_receiver_count_and_the_tap_rate() {
        let mut s = rich_snapshot();
        s.ui.sender.receivers = Vec::new();
        s.ui.sender.tap_frames_per_second = 47_998.6;
        let stats = send_vm(&s).stats;
        let value = |label: &str| stats.iter().find(|l| l.label == label).map(|l| l.value.clone());
        assert_eq!(value("Receivers").as_deref(), Some("Looking for receivers"));
        assert_eq!(value("Tap").as_deref(), Some("47999 frames/s"));
        s.ui.sender.receivers = vec!["A".into()];
        assert_eq!(send_vm(&s).stats.iter().find(|l| l.label == "Receivers").unwrap().value, "1 receiver found");
        s.ui.sender.receivers = vec!["A".into(), "B".into()];
        assert_eq!(receivers_label(2), "2 receivers found");
        assert!(send_vm(&s).sending && !send_vm(&idle_for_test()).sending);
    }

    fn idle_for_test() -> Snapshot {
        let mut s = rich_snapshot();
        s.ui.sender.running = false;
        s
    }

    #[test]
    fn the_phone_mic_line_follows_its_tone() {
        let mut s = rich_snapshot();
        assert_eq!(send_vm(&s).mic, None, "no mic system: no line");
        s.ui.mic.available = true;
        s.ui.mic.text = "Mic: Test Phone sending".into();
        s.ui.mic.tone = "live".into();
        let mic = send_vm(&s).mic.unwrap();
        assert_eq!((mic.status, mic.text.as_str(), mic.note), (Status::Ok, "Mic: Test Phone sending", None));
        s.ui.mic.tone = "error".into();
        s.ui.mic.note = Some("The mic feed failed.".into());
        let mic = send_vm(&s).mic.unwrap();
        assert_eq!(mic.status, Status::Problem);
        assert_eq!(mic.note.as_deref(), Some("The mic feed failed."), "the failure reason is kept");
    }

    #[test]
    fn automatic_mode_offers_the_output_buttons() {
        let vm = send_vm(&automatic_snapshot(false, false));
        assert_eq!(vm.headline, "Waiting: select iPhone (Mac Audio Bridge) as output");
        assert_eq!((vm.toggle_label.as_str(), &vm.toggle_command), ("Use iPhone as output", &Command::UseIphoneOutput));
        assert_eq!(vm.automatic.as_ref().unwrap().output_line, "Output: Built-in Speakers");
        let vm = send_vm(&automatic_snapshot(true, false));
        assert_eq!(vm.headline, "Sending as Test Mac (1)");
        assert_eq!(vm.toggle_label, "Switch back to Built-in Speakers");
        assert_eq!(vm.toggle_command, Command::SwitchBackOutput);
        let vm = send_vm(&automatic_snapshot(true, true));
        assert_eq!(vm.status, Status::Attention);
        assert_eq!(vm.headline, "Paused: iPhone used by Test Mac (2)");
        assert!(vm.automatic.as_ref().unwrap().can_resume);
        let mut s = automatic_snapshot(false, false);
        s.ui.sender.follow.as_mut().unwrap().driver_installed = false;
        let vm = send_vm(&s);
        assert_eq!(vm.status, Status::Problem);
        assert!(!vm.toggle_enabled);
    }

    #[test]
    fn a_streaming_sender_is_ok_with_stats() {
        let vm = send_vm(&rich_snapshot());
        assert_eq!(vm.status, Status::Ok);
        assert_eq!(vm.headline, "Streaming to Test Phone");
        assert_eq!(vm.toggle_label, "Stop sending");
        assert_eq!(vm.toggle_command, Command::StopSending);
        assert!(vm.automatic.is_none());
        assert_eq!(vm.volume_percent, 80);
        assert!(vm.can_mute);
        let labels: Vec<_> = vm.stats.iter().map(|l| l.label).collect();
        assert_eq!(labels, ["Phones", "Link", "Receivers", "Tap", "Packets", "Data"]);
        assert_eq!(vm.stats[4].value, "50/s · 24.0 kB/s");
    }

    #[test]
    fn stopped_sender_is_off_and_cannot_mute() {
        let mut s = rich_snapshot();
        s.ui.sender.running = false;
        let vm = send_vm(&s);
        assert_eq!(vm.status, Status::Off);
        assert_eq!(vm.toggle_label, "Start sending");
        assert!(!vm.can_mute);
        assert!(vm.stats.is_empty());
    }

    #[test]
    fn no_answer_is_a_problem_with_recovery_copy() {
        let mut s = rich_snapshot();
        s.ui.sender.link = Some("noResponse".into());
        let vm = send_vm(&s);
        assert_eq!(vm.status, Status::Problem);
        assert!(vm.problem.unwrap().contains("Is Audio Suite open on the phone?"));
        assert_eq!(status_bar_vm(&s).items[0].value, "Problem");
    }

    #[test]
    fn send_from_lists_inputs_then_outputs_with_the_bridge_selected() {
        let vm = send_vm(&rich_snapshot());
        let labels: Vec<_> = vm.devices.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Default input", "Built-in Microphone", "iPhone (Mac Audio Bridge)"]);
        assert_eq!(vm.output_start, 2);
        assert_eq!(vm.devices[2].note, Some("recommended"));
        assert_eq!(vm.devices[1].note, None);
        let selected: Vec<_> = vm.devices.iter().filter(|d| d.selected).collect();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].label, "iPhone (Mac Audio Bridge)");
    }

    /// `s` with this Mac's output and input known (macOS).
    pub(crate) fn with_sound(mut s: Snapshot) -> Snapshot {
        use suite_desktop_core::model::{SoundDevice, SystemSoundView};
        let device = |uid: &str, name: &str| SoundDevice { uid: uid.into(), name: name.into() };
        s.ui.system_sound = Some(SystemSoundView {
            outputs: vec![device("spk", "MacBook Pro Speakers"), device("bridge", "iPhone (Mac Audio Bridge)")],
            // Two phones of one name each lend a microphone: told apart by UID.
            inputs: vec![device("mic", "MacBook Pro Microphone"), device("p1", "iPhone Microphone"), device("p2", "iPhone Microphone")],
            output: Some("spk".into()),
            input: Some("p2".into()),
            output_volume: Some(0.42),
        });
        s
    }

    #[test]
    fn route_keeps_the_output_separate_from_a_microphone_stream() {
        let mut s = with_sound(Snapshot::empty());
        s.ui.settings.sender_default_input = true;
        let route = route_vm(&s, &send_vm(&s));
        assert!(route.local && route.input && !route.connected);
        assert_eq!(route.volume_percent, Some(42));
        assert_eq!(route.source, "Default input: iPhone Microphone");
        assert!(send_vm(&s).detail.contains("iPhone Microphone"));
        s.ui.sender.running = true;
        s.ui.sender.device = "iPhone Microphone".into();
        assert!(!route_vm(&s, &send_vm(&s)).connected);
        s.ui.sender.streaming_to = Some("Phone".into());
        let route = route_vm(&s, &send_vm(&s));
        assert!(route.connected && route.input);
        assert_eq!(route.output, "MacBook Pro Speakers");
        assert!(route.source.contains("iPhone Microphone"));
        assert_eq!(route.receiver, "Phone");
        s.ui.sender.link = Some("noResponse".into());
        assert!(!route_vm(&s, &send_vm(&s)).connected);
    }

    #[test]
    fn local_output_and_app_activity_do_not_require_a_sender() {
        let mut s = Snapshot::empty();
        assert_eq!(local_audio(&s), None);
        s = with_sound(s);
        assert_eq!(local_audio(&s).unwrap().1, "Activity unavailable");
        s.apps.supported = true;
        assert_eq!(local_audio(&s).unwrap().1, "No active apps");
        s.apps.apps.push(suite_desktop_core::apps::AppRow {
            key: "player".into(), name: "Player".into(), volume: 1., muted: false,
            preset: "flat", playing: true, processing: false, error: None,
        });
        assert!(!s.ui.sender.running);
        assert_eq!(local_audio(&s), Some(("MacBook Pro Speakers", "Active: Player".into())));
        s.apps.apps[0].muted = true;
        assert_eq!(app_activity(&s.apps), "Active: Player (muted)");
        s.apps.apps[0].playing = false;
        s.apps.apps[0].processing = true;
        assert_eq!(app_activity(&s.apps), "No active apps");
        s.ui.system_sound.as_mut().unwrap().output = Some("bridge".into());
        assert_eq!(local_audio(&s).unwrap().0, "iPhone (Mac Audio Bridge)");
    }

    #[test]
    fn the_macs_sound_selects_the_system_defaults_by_uid() {
        assert_eq!(sound_vm(&rich_snapshot()), None, "unknown off macOS");
        let vm = sound_vm(&with_sound(rich_snapshot())).unwrap();
        let picked = |options: &[OptionVm]| options.iter().map(|o| o.selected).collect::<Vec<_>>();
        assert_eq!(picked(&vm.outputs), [true, false]);
        assert_eq!(picked(&vm.inputs), [false, false, true], "the second phone's microphone only");
        assert_eq!(vm.volume_percent, Some(42));
        assert_eq!(
            vm.outputs[1].command,
            Command::SetSystemDevice { input: false, uid: "bridge".into(), name: "iPhone (Mac Audio Bridge)".into() }
        );
    }

    #[test]
    fn send_from_names_the_default_input_it_follows() {
        let vm = send_vm(&with_sound(rich_snapshot()));
        assert_eq!(vm.devices[0].label, "Default input: iPhone Microphone");
        assert_eq!(vm.devices[0].command, Command::SetSendDevice(None));
    }

    #[test]
    fn send_from_groups_by_kind_whatever_the_order_and_puts_the_bridge_first_among_outputs() {
        let mut s = rich_snapshot();
        s.ui.capture_devices = vec![
            CaptureDevice { name: "EV2450".into(), kind: DeviceKind::Output, bridge: false },
            CaptureDevice { name: "USB Mic".into(), kind: DeviceKind::Input, bridge: false },
            CaptureDevice { name: "iPhone (Mac Audio Bridge)".into(), kind: DeviceKind::Output, bridge: true },
            CaptureDevice { name: "AirPods".into(), kind: DeviceKind::Input, bridge: false },
        ];
        let vm = send_vm(&s);
        let labels: Vec<_> = vm.devices.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Default input", "USB Mic", "AirPods", "iPhone (Mac Audio Bridge)", "EV2450"]);
        assert_eq!(vm.output_start, 3);
    }

    #[test]
    fn a_two_way_device_shows_by_its_name_in_both_groups() {
        let mut s = rich_snapshot();
        s.ui.capture_devices = vec![
            CaptureDevice { name: "Background Music".into(), kind: DeviceKind::Input, bridge: false },
            CaptureDevice { name: "Background Music (output)".into(), kind: DeviceKind::Output, bridge: false },
        ];
        s.ui.settings.sender_device = Some("Background Music (output)".into());
        let vm = send_vm(&s);
        let labels: Vec<_> = vm.devices.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Default input", "Background Music", "Background Music"]);
        assert_eq!(vm.devices[2].command, Command::SetSendDevice(Some("Background Music (output)".into())));
        let selected: Vec<usize> = vm.devices.iter().enumerate().filter(|(_, d)| d.selected).map(|(i, _)| i).collect();
        assert_eq!(selected, [2]);
    }

    #[test]
    fn without_outputs_the_output_group_starts_past_the_end() {
        let mut s = rich_snapshot();
        s.ui.capture_devices = vec![CaptureDevice { name: "USB Mic".into(), kind: DeviceKind::Input, bridge: false }];
        let vm = send_vm(&s);
        assert_eq!(vm.devices.len(), 2);
        assert_eq!(vm.output_start, vm.devices.len());
    }

    #[test]
    fn a_saved_receiver_that_is_away_stays_listed() {
        let mut s = rich_snapshot();
        s.ui.sender.selected_receiver = Some("Away Phone".into());
        let vm = send_vm(&s);
        let away = vm.receivers.iter().find(|r| r.label == "Away Phone").unwrap();
        assert!(away.selected);
        assert_eq!(away.note, Some("not found now"));
        assert!(!vm.receivers[0].selected, "automatic is not selected");
    }

    #[test]
    fn exactly_one_quality_is_selected() {
        let vm = send_vm(&rich_snapshot());
        assert_eq!(vm.qualities.iter().filter(|q| q.selected).count(), 1);
    }

    #[test]
    fn driver_states_map_to_status_and_actions() {
        let mut d = rich_snapshot().driver;
        let vm = driver_vm(&d);
        assert_eq!(vm.status, Status::Attention);
        assert_eq!(vm.headline, "Audio driver update: 1.0 → 1.1");
        assert_eq!(vm.primary, Some(("Update".into(), Command::InstallDriver)));
        assert_eq!(vm.secondary, Some(("Remove".into(), Command::RemoveDriver)));
        d.state = DriverState::Missing;
        d.installed = None;
        d.can_remove = false;
        let vm = driver_vm(&d);
        assert_eq!(vm.status, Status::Problem);
        assert_eq!(vm.primary.unwrap().0, "Install");
        assert!(vm.secondary.is_none());
        d.state = DriverState::Current;
        d.installed = Some("1.1".into());
        d.can_install = false;
        let vm = driver_vm(&d);
        assert_eq!(vm.status, Status::Ok);
        assert!(vm.primary.is_none());
        assert_eq!(vm.short, "1.1");
    }

    #[test]
    fn status_bar_shows_live_numbers_only_while_sending() {
        let s = rich_snapshot();
        let vm = status_bar_vm(&s);
        assert_eq!(vm.items.len(), 5);
        assert_eq!(vm.live[0].value, "192 kbit/s");
        let mut idle = s.clone();
        idle.ui.sender.running = false;
        assert!(status_bar_vm(&idle).live.is_empty());
        assert_eq!(status_bar_vm(&idle).items[0].status, Some(Status::Off));
    }
}
