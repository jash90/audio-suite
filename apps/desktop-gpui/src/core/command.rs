//! The single command registry. Every action the app can take is one
//! [`Command`]; the tray menu, the ⌘K palette, the keyboard map and every
//! button in every look call the same value, and this module is the only
//! place that names and describes them.
//!
//! Commands come in three kinds ([`Target`]): backend work (the engine, the
//! settings, the driver), shell work (window, palette, look, quit) and
//! intents a look interprets in its own layout (navigate, list moves). A
//! look that has no button for a command can still run it from the palette.

use crate::core::apps_area::AppAction;
use crate::core::devices_area::HandoffAction;
use crate::core::look_id::LookId;
use crate::core::settings_area::PreferenceAction;
use crate::core::view_model::Snapshot;
use bridge_proto::media::MediaCommand;
use suite_desktop_core::driver::DriverState;

/// The app's areas, independent of how a look lays them out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    Activity,
    Send,
    Receive,
    Apps,
    Devices,
    Network,
    Settings,
}

impl Area {
    pub const ALL: [Area; 7] =
        [Area::Activity, Area::Send, Area::Receive, Area::Apps, Area::Devices, Area::Network, Area::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Area::Activity => "Activity",
            Area::Send => "Stream",
            Area::Receive => "Listen",
            Area::Apps => "Apps",
            Area::Devices => "Devices",
            Area::Network => "Network",
            Area::Settings => "Settings",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Area::Activity => "Everything that happened, newest problems first.",
            Area::Send => "Stream what plays on this Mac to a phone on Wi-Fi or over Tailscale.",
            Area::Receive => "Play another Mac's stream on this Mac.",
            Area::Apps => "Volume and EQ for each app.",
            Area::Devices => "Move Bluetooth devices between your Macs.",
            Area::Network => "Reach the phone outside Wi-Fi through Tailscale, or type its address.",
            Area::Settings => "Driver, login and Bluetooth idle rules.",
        }
    }

    /// Built in this version of the native window. The others are listed so
    /// the layout is complete, and say where to find them meanwhile.
    pub fn available(self) -> bool {
        matches!(
            self,
            Area::Activity | Area::Send | Area::Receive | Area::Network | Area::Apps | Area::Devices | Area::Settings
        )
    }
}

/// One action. Parameterised variants carry the value they set.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    // Send
    ToggleSending,
    StartSending,
    StopSending,
    /// The capture device (`None`: the default input).
    SetSendDevice(Option<String>),
    /// This Mac's default input (`input`) or output, by Core Audio UID, as
    /// System Settings > Sound picks it; `name` is for feedback lines.
    SetSystemDevice { input: bool, uid: String, name: String },
    /// This Mac's output volume, 0 to 1, as the volume keys set it.
    SetSystemVolume(f32),
    /// The receiver to stream to (`None`: automatic).
    SelectReceiver(Option<String>),
    /// A `StreamQuality` raw value.
    SetQuality(String),
    /// 0.0 ..= 1.0; buttons and sliders commit on release.
    SetSendVolume(f32),
    ToggleMute,
    SetMediaControl(bool),
    /// Previous, play / pause or next for this Mac's player (the Now
    /// Playing card's buttons; the commands the phone sends).
    Media(MediaCommand),
    /// Write the sender's stats and event JSONL files (from the next start).
    SetStatsLog(bool),
    RefreshDevices,
    // Automatic mode: streams while the Mac's output is the bridge
    SetFollowOutput(bool),
    UseIphoneOutput,
    SwitchBackOutput,
    ResumeStreaming,
    // Driver
    InstallDriver,
    RemoveDriver,
    // Both sides
    StopAll,
    // Listen (play another Mac here)
    /// Plays this Mac (a running receiver switches to it).
    StartListening(String),
    StopListening,
    /// 0.0 ..= 1.0.
    SetListenVolume(f32),
    // Network
    /// A typed manual address: an IP or a tailnet name, optional `:port`.
    UseManualAddress(String),
    UseReceivers,
    /// An `InternetQuality` raw value.
    SetInternetQuality(String),
    /// Asks for an address to type (the shell's prompt).
    EnterManualAddress,
    /// Opens a System Settings pane (a permission's fix).
    OpenSystemSettings(String),
    // Areas with their own action lists (see each module)
    App(AppAction),
    Handoff(HandoffAction),
    Preference(PreferenceAction),
    // Shell
    OpenPalette,
    ShowWindow,
    HideWindow,
    SwitchLook(LookId),
    Quit,
    // Intents a look interprets
    Navigate(Area),
    ToggleDetails,
    FocusSearch,
    ListNext,
    ListPrevious,
    Peek,
    MarkDone,
    MarkAllDone,
    ClearDone,
    RunPrimary,
    RunSecondary,
    Cancel,
}

/// Who carries a command out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The engine and the settings, off the main thread.
    Backend,
    /// The window, the palette, the look, quitting.
    Shell,
    /// The current look (it may ignore an intent that means nothing in it).
    Look,
}

/// A command without its value: what tests and docs enumerate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandKind {
    ToggleSending,
    StartSending,
    StopSending,
    SetSendDevice,
    SetSystemDevice,
    SetSystemVolume,
    SelectReceiver,
    SetQuality,
    SetSendVolume,
    ToggleMute,
    SetMediaControl,
    Media,
    SetStatsLog,
    RefreshDevices,
    SetFollowOutput,
    UseIphoneOutput,
    SwitchBackOutput,
    ResumeStreaming,
    InstallDriver,
    RemoveDriver,
    StopAll,
    StartListening,
    StopListening,
    SetListenVolume,
    UseManualAddress,
    UseReceivers,
    SetInternetQuality,
    EnterManualAddress,
    OpenSystemSettings,
    App,
    Handoff,
    Preference,
    OpenPalette,
    ShowWindow,
    HideWindow,
    SwitchLook,
    Quit,
    Navigate,
    ToggleDetails,
    FocusSearch,
    ListNext,
    ListPrevious,
    Peek,
    MarkDone,
    MarkAllDone,
    ClearDone,
    RunPrimary,
    RunSecondary,
    Cancel,
}

impl CommandKind {
    pub const ALL: [CommandKind; 49] = [
        CommandKind::ToggleSending,
        CommandKind::StartSending,
        CommandKind::StopSending,
        CommandKind::SetSendDevice,
        CommandKind::SetSystemDevice,
        CommandKind::SetSystemVolume,
        CommandKind::SelectReceiver,
        CommandKind::SetQuality,
        CommandKind::SetSendVolume,
        CommandKind::ToggleMute,
        CommandKind::SetMediaControl,
        CommandKind::Media,
        CommandKind::SetStatsLog,
        CommandKind::RefreshDevices,
        CommandKind::SetFollowOutput,
        CommandKind::UseIphoneOutput,
        CommandKind::SwitchBackOutput,
        CommandKind::ResumeStreaming,
        CommandKind::InstallDriver,
        CommandKind::RemoveDriver,
        CommandKind::StopAll,
        CommandKind::StartListening,
        CommandKind::StopListening,
        CommandKind::SetListenVolume,
        CommandKind::UseManualAddress,
        CommandKind::UseReceivers,
        CommandKind::SetInternetQuality,
        CommandKind::EnterManualAddress,
        CommandKind::OpenSystemSettings,
        CommandKind::App,
        CommandKind::Handoff,
        CommandKind::Preference,
        CommandKind::OpenPalette,
        CommandKind::ShowWindow,
        CommandKind::HideWindow,
        CommandKind::SwitchLook,
        CommandKind::Quit,
        CommandKind::Navigate,
        CommandKind::ToggleDetails,
        CommandKind::FocusSearch,
        CommandKind::ListNext,
        CommandKind::ListPrevious,
        CommandKind::Peek,
        CommandKind::MarkDone,
        CommandKind::MarkAllDone,
        CommandKind::ClearDone,
        CommandKind::RunPrimary,
        CommandKind::RunSecondary,
        CommandKind::Cancel,
    ];

    /// Moves inside the focused list or panel: keys only, never listed in
    /// the palette (they mean nothing without a focused list).
    pub fn key_only(self) -> bool {
        matches!(
            self,
            CommandKind::ListNext
                | CommandKind::ListPrevious
                | CommandKind::Peek
                | CommandKind::MarkDone
                | CommandKind::RunPrimary
                | CommandKind::RunSecondary
                | CommandKind::Cancel
                | CommandKind::FocusSearch
                | CommandKind::OpenPalette
        )
    }
}

impl Command {
    /// What the title bar's send toggle (and its key) runs: the commands
    /// its spinner stands for.
    pub fn is_send_toggle(&self) -> bool {
        matches!(
            self,
            Command::ToggleSending
                | Command::StartSending
                | Command::StopSending
                | Command::UseIphoneOutput
                | Command::SwitchBackOutput
        )
    }

    pub fn kind(&self) -> CommandKind {
        match self {
            Command::ToggleSending => CommandKind::ToggleSending,
            Command::StartSending => CommandKind::StartSending,
            Command::StopSending => CommandKind::StopSending,
            Command::SetSendDevice(_) => CommandKind::SetSendDevice,
            Command::SetSystemDevice { .. } => CommandKind::SetSystemDevice,
            Command::SetSystemVolume(_) => CommandKind::SetSystemVolume,
            Command::SelectReceiver(_) => CommandKind::SelectReceiver,
            Command::SetQuality(_) => CommandKind::SetQuality,
            Command::SetSendVolume(_) => CommandKind::SetSendVolume,
            Command::ToggleMute => CommandKind::ToggleMute,
            Command::SetMediaControl(_) => CommandKind::SetMediaControl,
            Command::Media(_) => CommandKind::Media,
            Command::SetStatsLog(_) => CommandKind::SetStatsLog,
            Command::RefreshDevices => CommandKind::RefreshDevices,
            Command::SetFollowOutput(_) => CommandKind::SetFollowOutput,
            Command::UseIphoneOutput => CommandKind::UseIphoneOutput,
            Command::SwitchBackOutput => CommandKind::SwitchBackOutput,
            Command::ResumeStreaming => CommandKind::ResumeStreaming,
            Command::InstallDriver => CommandKind::InstallDriver,
            Command::RemoveDriver => CommandKind::RemoveDriver,
            Command::StopAll => CommandKind::StopAll,
            Command::StartListening(_) => CommandKind::StartListening,
            Command::StopListening => CommandKind::StopListening,
            Command::SetListenVolume(_) => CommandKind::SetListenVolume,
            Command::UseManualAddress(_) => CommandKind::UseManualAddress,
            Command::UseReceivers => CommandKind::UseReceivers,
            Command::SetInternetQuality(_) => CommandKind::SetInternetQuality,
            Command::EnterManualAddress => CommandKind::EnterManualAddress,
            Command::OpenSystemSettings(_) => CommandKind::OpenSystemSettings,
            Command::App(_) => CommandKind::App,
            Command::Handoff(_) => CommandKind::Handoff,
            Command::Preference(_) => CommandKind::Preference,
            Command::OpenPalette => CommandKind::OpenPalette,
            Command::ShowWindow => CommandKind::ShowWindow,
            Command::HideWindow => CommandKind::HideWindow,
            Command::SwitchLook(_) => CommandKind::SwitchLook,
            Command::Quit => CommandKind::Quit,
            Command::Navigate(_) => CommandKind::Navigate,
            Command::ToggleDetails => CommandKind::ToggleDetails,
            Command::FocusSearch => CommandKind::FocusSearch,
            Command::ListNext => CommandKind::ListNext,
            Command::ListPrevious => CommandKind::ListPrevious,
            Command::Peek => CommandKind::Peek,
            Command::MarkDone => CommandKind::MarkDone,
            Command::MarkAllDone => CommandKind::MarkAllDone,
            Command::ClearDone => CommandKind::ClearDone,
            Command::RunPrimary => CommandKind::RunPrimary,
            Command::RunSecondary => CommandKind::RunSecondary,
            Command::Cancel => CommandKind::Cancel,
        }
    }

    pub fn target(&self) -> Target {
        match self.kind() {
            CommandKind::ToggleSending
            | CommandKind::StartSending
            | CommandKind::StopSending
            | CommandKind::SetSendDevice
            | CommandKind::SetSystemDevice
            | CommandKind::SetSystemVolume
            | CommandKind::SelectReceiver
            | CommandKind::SetQuality
            | CommandKind::SetSendVolume
            | CommandKind::ToggleMute
            | CommandKind::SetMediaControl
            | CommandKind::Media
            | CommandKind::SetStatsLog
            | CommandKind::RefreshDevices
            | CommandKind::SetFollowOutput
            | CommandKind::UseIphoneOutput
            | CommandKind::SwitchBackOutput
            | CommandKind::ResumeStreaming
            | CommandKind::InstallDriver
            | CommandKind::RemoveDriver
            | CommandKind::StopAll
            | CommandKind::StartListening
            | CommandKind::StopListening
            | CommandKind::SetListenVolume
            | CommandKind::UseManualAddress
            | CommandKind::UseReceivers
            | CommandKind::SetInternetQuality
            | CommandKind::App
            | CommandKind::Handoff
            | CommandKind::Preference => Target::Backend,
            CommandKind::EnterManualAddress
            | CommandKind::OpenSystemSettings
            | CommandKind::OpenPalette
            | CommandKind::ShowWindow
            | CommandKind::HideWindow
            | CommandKind::SwitchLook
            | CommandKind::Quit => Target::Shell,
            CommandKind::Navigate
            | CommandKind::ToggleDetails
            | CommandKind::FocusSearch
            | CommandKind::ListNext
            | CommandKind::ListPrevious
            | CommandKind::Peek
            | CommandKind::MarkDone
            | CommandKind::MarkAllDone
            | CommandKind::ClearDone
            | CommandKind::RunPrimary
            | CommandKind::RunSecondary
            | CommandKind::Cancel => Target::Look,
        }
    }

    /// Asks first: the driver actions open an administrator prompt and
    /// restart Core Audio.
    /// Forgetting a Mac unpairs it on both sides.
    pub fn needs_confirmation(&self) -> bool {
        matches!(self, Command::InstallDriver | Command::RemoveDriver | Command::Handoff(HandoffAction::Forget { .. }))
    }

    /// Asks for a line of text first (a pairing code); see [`Command::with_text`].
    pub fn needs_text(&self) -> bool {
        self.text_prompt().is_some()
    }

    /// What to ask when the command needs text.
    pub fn text_prompt(&self) -> Option<TextPrompt> {
        match self {
            Command::Handoff(action) => action.text_prompt(),
            _ => None,
        }
    }

    /// This command with the text the user typed (`None`: it takes none).
    pub fn with_text(&self, text: &str) -> Option<Command> {
        match self {
            Command::Handoff(action) => action.with_text(text).map(Command::Handoff),
            _ => None,
        }
    }

    /// The area a command belongs to, for its feedback lines.
    pub fn area(&self) -> Area {
        match self {
            Command::InstallDriver | Command::RemoveDriver | Command::Preference(_) => Area::Settings,
            Command::App(_) => Area::Apps,
            Command::Handoff(_) => Area::Devices,
            other => crate::core::listen::area_of(other).or_else(|| crate::core::network::area_of(other)).unwrap_or(Area::Send),
        }
    }

    /// A short name for feedback lines ("Start sending failed: ...").
    pub fn title(&self) -> String {
        match self {
            Command::ToggleSending => "Start or stop sending".into(),
            Command::StartSending => "Start sending".into(),
            Command::StopSending => "Stop sending".into(),
            Command::SetSendDevice(None) => "Send from: Default input".into(),
            Command::SetSendDevice(Some(name)) => format!("Send from: {name}"),
            Command::SetSystemDevice { input: true, name, .. } => format!("Mac input: {name}"),
            Command::SetSystemDevice { input: false, name, .. } => format!("Mac output: {name}"),
            Command::SetSystemVolume(v) => format!("Mac volume: {} %", (v * 100.0).round()),
            Command::SelectReceiver(None) => "Stream to: Automatic".into(),
            Command::SelectReceiver(Some(name)) => format!("Stream to: {name}"),
            Command::SetQuality(raw) => format!("Quality: {raw}"),
            Command::SetSendVolume(v) => format!("Send volume: {} %", (v * 100.0).round()),
            Command::ToggleMute => "Mute or unmute the stream".into(),
            Command::SetMediaControl(true) => "Let the phone control this Mac's player".into(),
            Command::SetMediaControl(false) => "Stop the phone controlling this Mac's player".into(),
            Command::Media(MediaCommand::Play) => "Play".into(),
            Command::Media(MediaCommand::Pause) => "Pause".into(),
            Command::Media(MediaCommand::TogglePlayPause) => "Play or pause".into(),
            Command::Media(MediaCommand::NextTrack) => "Next track".into(),
            Command::Media(MediaCommand::PreviousTrack) => "Previous track".into(),
            Command::SetStatsLog(true) => "Write the stream's stats log".into(),
            Command::SetStatsLog(false) => "Stop writing the stream's stats log".into(),
            Command::RefreshDevices => "Look for devices again".into(),
            Command::SetFollowOutput(true) => "Start by itself: turn on (sends while the output is iPhone)".into(),
            Command::SetFollowOutput(false) => "Start by itself: turn off".into(),
            Command::UseIphoneOutput => "Use iPhone as output".into(),
            Command::SwitchBackOutput => "Switch the output back".into(),
            Command::ResumeStreaming => "Resume streaming to iPhone".into(),
            Command::InstallDriver => "Install the audio driver".into(),
            Command::RemoveDriver => "Remove the audio driver".into(),
            Command::StopAll => "Stop sending and receiving".into(),
            Command::StartListening(mac) => format!("Play {mac} here"),
            Command::StopListening => "Stop listening".into(),
            Command::SetListenVolume(v) => format!("Listen volume: {} %", (v * 100.0).round()),
            Command::UseManualAddress(address) => format!("Stream to {address}"),
            Command::UseReceivers => "Use the receivers on the network".into(),
            Command::SetInternetQuality(raw) => format!("Internet quality: {raw}"),
            Command::EnterManualAddress => "Stream to an address".into(),
            Command::OpenSystemSettings(_) => "Open System Settings".into(),
            Command::App(action) => action.title(),
            Command::Handoff(action) => action.title(),
            Command::Preference(action) => action.title(),
            Command::OpenPalette => "All commands".into(),
            Command::ShowWindow => "Open Audio Suite".into(),
            Command::HideWindow => "Close the window".into(),
            Command::SwitchLook(look) => format!("Switch look: {}", look.name()),
            Command::Quit => "Quit Audio Suite".into(),
            Command::Navigate(area) => format!("Go to {}", area.label()),
            Command::ToggleDetails => "Show or hide the stream's details".into(),
            Command::FocusSearch => "Search this list".into(),
            Command::ListNext => "Next item".into(),
            Command::ListPrevious => "Previous item".into(),
            Command::Peek => "Peek at the selected item".into(),
            Command::MarkDone => "Mark done".into(),
            Command::MarkAllDone => "Mark all activity done".into(),
            Command::ClearDone => "Clear the activity marked done".into(),
            Command::RunPrimary => "Run the primary action".into(),
            Command::RunSecondary => "Run the secondary action".into(),
            Command::Cancel => "Cancel".into(),
        }
    }
}

/// A question for one line of text (the shell shows it; any look gets it).
#[derive(Clone, Debug, PartialEq)]
pub struct TextPrompt {
    pub title: String,
    pub detail: String,
    pub placeholder: &'static str,
    pub ok: &'static str,
}

/// One row of the ⌘K palette.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteEntry {
    pub command: Command,
    /// Group heading ("Stream", "Go to", ...), in [`GROUP_ORDER`].
    pub group: &'static str,
    pub label: String,
    /// Extra words the search matches.
    pub keywords: &'static [&'static str],
    /// The current choice of a pick list (drawn with a check).
    pub checked: bool,
}

pub const GROUP_ORDER: [&str; 12] =
    ["Stream", "Listen", "Network", "Apps", "Devices", "Settings", "Driver", "Go to", "View", "Look", "App", "Activity"];

pub(crate) fn entry(command: Command, group: &'static str, label: impl Into<String>) -> PaletteEntry {
    PaletteEntry { command, group, label: label.into(), keywords: &[], checked: false }
}

impl PaletteEntry {
    pub(crate) fn keywords(mut self, words: &'static [&'static str]) -> Self {
        self.keywords = words;
        self
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Case-insensitive match of every word of `query` against the group,
    /// label and keywords. An empty query matches.
    pub fn matches(&self, query: &str) -> bool {
        let haystack = format!("{} {} {}", self.group, self.label, self.keywords.join(" ")).to_lowercase();
        query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
    }
}

/// Everything the palette offers right now, in display order. State
/// dependent: "Start sending" or "Stop sending", one entry per capture
/// device, quality and receiver, driver actions only when possible.
pub fn palette_entries(snapshot: &Snapshot, current_look: LookId) -> Vec<PaletteEntry> {
    let ui = &snapshot.ui;
    let sender = &ui.sender;
    let mut out = Vec::new();

    // Stream. Automatic mode replaces Start / Stop and the device pick
    // with the output buttons.
    if let Some(follow) = &sender.follow {
        if follow.driver_installed {
            out.push(if follow.output_is_ours {
                let back = follow.previous_output.clone().unwrap_or_else(|| "built-in output".into());
                entry(Command::SwitchBackOutput, "Stream", format!("Switch back to {back}")).keywords(&["stop", "output", "speakers"])
            } else {
                entry(Command::UseIphoneOutput, "Stream", "Use iPhone as output").keywords(&["start", "send", "stream", "output"])
            });
        }
        if follow.output_is_ours && follow.released {
            out.push(entry(Command::ResumeStreaming, "Stream", "Resume streaming to iPhone").keywords(&["play", "continue"]));
        }
    } else {
        out.push(if sender.running {
            entry(Command::StopSending, "Stream", "Stop sending").keywords(&["send", "stream", "off"])
        } else {
            entry(Command::StartSending, "Stream", "Start sending").keywords(&["send", "stream", "on", "play"])
        });
    }
    if sender.follow_supported {
        let on = ui.settings.follow_output;
        out.push(
            entry(Command::SetFollowOutput(!on), "Stream", "Start by itself when the output is iPhone")
                .keywords(&["start by itself", "automatic", "follow", "output", "bridge"])
                .checked(on),
        );
    }
    if sender.running {
        let label = if sender.muted { "Unmute the stream" } else { "Mute the stream" };
        out.push(entry(Command::ToggleMute, "Stream", label).keywords(&["silence", "sound"]));
    }
    let selected_device = selected_device(snapshot);
    out.push(
        entry(Command::SetSendDevice(None), "Stream", "Send from: Default input")
            .keywords(&["device", "capture", "input", "source"])
            .checked(selected_device.is_none()),
    );
    for device in &ui.capture_devices {
        let label = format!("Send from: {}", device.name);
        out.push(
            entry(Command::SetSendDevice(Some(device.name.clone())), "Stream", label)
                .keywords(&["device", "capture", "source"])
                .checked(selected_device.as_deref() == Some(device.name.as_str())),
        );
    }
    if let Some(sound) = &ui.system_sound {
        for input in [false, true] {
            let keywords: &'static [&'static str] =
                if input { &["input", "microphone", "mic", "sound", "system"] } else { &["output", "speakers", "headphones", "sound", "system"] };
            for device in sound.devices(input) {
                let command = Command::SetSystemDevice { input, uid: device.uid.clone(), name: device.name.clone() };
                let label = command.title();
                out.push(
                    entry(command, "Mac sound", label)
                        .keywords(keywords)
                        .checked(sound.selected(input) == Some(device.uid.as_str())),
                );
            }
        }
        if let Some(current) = sound.output_volume {
            for percent in [0u8, 25, 50, 75, 100] {
                let command = Command::SetSystemVolume(f32::from(percent) / 100.0);
                let label = command.title();
                out.push(
                    entry(command, "Mac sound", label)
                        .keywords(&["volume", "loudness", "output", "system"])
                        .checked((current * 100.0).round() as u8 == percent),
                );
            }
        }
    }
    out.push(
        entry(Command::SelectReceiver(None), "Stream", "Stream to: Automatic")
            .keywords(&["receiver", "phone", "target"])
            .checked(sender.selected_receiver.is_none()),
    );
    for receiver in receiver_names(snapshot) {
        let checked = sender.selected_receiver.as_deref() == Some(receiver.as_str());
        out.push(
            entry(Command::SelectReceiver(Some(receiver.clone())), "Stream", format!("Stream to: {receiver}"))
                .keywords(&["receiver", "phone", "target"])
                .checked(checked),
        );
    }
    for quality in &ui.qualities {
        out.push(
            entry(Command::SetQuality(quality.value.clone()), "Stream", format!("Quality: {}", quality.label))
                .keywords(&["bitrate", "codec", "opus"])
                .checked(sender.quality == quality.value),
        );
    }
    for percent in [0u8, 25, 50, 75, 100] {
        out.push(
            entry(Command::SetSendVolume(f32::from(percent) / 100.0), "Stream", format!("Send volume: {percent} %"))
                .keywords(&["level", "loudness"])
                .checked((sender.volume * 100.0).round() as u8 == percent),
        );
    }
    let media = ui.media.enabled;
    out.push(
        entry(
            Command::SetMediaControl(!media),
            "Stream",
            if media { "Phone controls this Mac's player: turn off" } else { "Phone controls this Mac's player: turn on" },
        )
        .keywords(&["media", "now playing", "play", "pause"]),
    );
    crate::core::now_playing::palette_entries(snapshot, &mut out);
    let stats_log = ui.settings.stats_log;
    out.push(
        entry(
            Command::SetStatsLog(!stats_log),
            "Stream",
            if stats_log { "Stats log: turn off" } else { "Stats log: turn on (from the next start)" },
        )
        .keywords(&["log", "stats", "jsonl", "diagnostics"]),
    );
    out.push(entry(Command::RefreshDevices, "Stream", "Look for devices again").keywords(&["refresh", "rescan"]));
    if snapshot.sending() || ui.receiver.running {
        out.push(entry(Command::StopAll, "Stream", "Stop sending and receiving").keywords(&["stop", "off"]));
    }
    if let Some(permission) = crate::core::permission::permission_vm(snapshot) {
        out.push(
            entry(permission.command, "Stream", format!("Fix: {}", permission.title))
                .keywords(&["permission", "privacy", "settings", "allow"]),
        );
    }
    crate::core::listen::palette_entries(snapshot, &mut out);
    crate::core::network::palette_entries(snapshot, &mut out);

    crate::core::apps_area::palette(snapshot, &mut out);
    crate::core::devices_area::palette(snapshot, &mut out);
    crate::core::settings_area::palette(snapshot, &mut out);

    // Driver
    let driver = &snapshot.driver;
    if driver.can_install {
        let label = if driver.state == DriverState::Outdated {
            match &driver.bundled {
                Some(version) => format!("Update the audio driver to {version}"),
                None => "Update the audio driver".to_owned(),
            }
        } else {
            "Install the audio driver".to_owned()
        };
        out.push(entry(Command::InstallDriver, "Driver", label).keywords(&["bridge", "hal", "plug-in"]));
    }
    if driver.can_remove {
        out.push(entry(Command::RemoveDriver, "Driver", "Remove the audio driver").keywords(&["uninstall", "hal"]));
    }

    // Go to
    for area in Area::ALL {
        out.push(entry(Command::Navigate(area), "Go to", area.label()).keywords(&["view", "show"]));
    }

    // View
    out.push(entry(Command::ToggleDetails, "View", "Show or hide the stream's details").keywords(&["details", "stats", "numbers"]));

    // Look
    for look in LookId::ALL {
        out.push(
            entry(Command::SwitchLook(look), "Look", format!("Switch look: {}", look.name()))
                .keywords(&["layout", "appearance", "theme"])
                .checked(look == current_look),
        );
    }

    // App
    out.push(entry(Command::HideWindow, "App", "Close the window").keywords(&["hide"]));
    out.push(entry(Command::Quit, "App", "Quit Audio Suite").keywords(&["exit"]));

    // Activity
    out.push(entry(Command::MarkAllDone, "Activity", "Mark all activity done").keywords(&["read", "clear"]));
    out.push(entry(Command::ClearDone, "Activity", "Clear done activity").keywords(&["remove", "delete", "clear", "done", "crossed out"]));

    out
}

/// The entries that match `query`, keeping the registry order.
pub fn filter_entries<'a>(entries: &'a [PaletteEntry], query: &str) -> Vec<&'a PaletteEntry> {
    entries.iter().filter(|entry| entry.matches(query)).collect()
}

/// The device a start uses: the saved one, else the bridge loopback when
/// present and the default input was not chosen on purpose (as
/// `AppCore::effective_device`), else `None` (the default input).
pub fn selected_device(snapshot: &Snapshot) -> Option<String> {
    let ui = &snapshot.ui;
    if let Some(device) = &ui.settings.sender_device {
        return Some(device.clone());
    }
    if ui.settings.sender_default_input {
        return None;
    }
    ui.capture_devices.iter().find(|d| d.bridge && d.kind == suite_desktop_core::model::DeviceKind::Output).map(|d| d.name.clone())
}

/// Visible receivers plus the saved pick (so the pick stays listed while
/// its phone is away).
pub fn receiver_names(snapshot: &Snapshot) -> Vec<String> {
    let sender = &snapshot.ui.sender;
    let mut names = sender.receivers.clone();
    if let Some(selected) = &sender.selected_receiver {
        if !names.contains(selected) {
            names.push(selected.clone());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keymap::KEYMAP;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn every_command_kind_is_reachable_in_every_look() {
        // State-dependent entries: a running and a stopped sender, and
        // automatic mode waiting for the output and paused by a phone.
        let running = crate::core::view_model::tests::with_sound(rich_snapshot());
        let mut stopped = running.clone();
        stopped.ui.sender.running = false;
        let waiting = crate::core::view_model::tests::automatic_snapshot(false, false);
        let released = crate::core::view_model::tests::automatic_snapshot(true, true);
        // Listen playing a Mac, Network with peers and a chosen address, and
        // a permission in the way.
        let playing = crate::core::listen::tests::playing_snapshot();
        let manual = crate::core::network::tests::manual_snapshot();
        let permission = crate::core::permission::tests::permission_snapshot();
        for look in LookId::ALL {
            let mut entries = palette_entries(&running, look);
            for state in [&stopped, &waiting, &released, &playing, &manual, &permission] {
                entries.extend(palette_entries(state, look));
            }
            for kind in CommandKind::ALL {
                let in_palette = entries.iter().any(|e| e.command.kind() == kind);
                let on_key = KEYMAP.iter().any(|binding| binding.command.kind() == kind);
                let in_tray = crate::core::tray_model::MENU.iter().any(|item| item.command.kind() == kind);
                if kind.key_only() {
                    assert!(on_key, "{kind:?} is key-only but has no key");
                } else {
                    // ToggleSending is on ⌘↩; the palette offers it as Start or Stop.
                    assert!(in_palette || in_tray || on_key, "{kind:?} is unreachable in {look:?} without a look's button");
                }
            }
            // A look never needs its own buttons: the palette alone runs
            // every command a look could show (all but the list keys, the
            // tray's window commands and ⌘↩'s toggle).
            for kind in CommandKind::ALL {
                let tray_or_toggle = matches!(kind, CommandKind::ShowWindow | CommandKind::ToggleSending);
                if !kind.key_only() && !tray_or_toggle {
                    assert!(entries.iter().any(|e| e.command.kind() == kind), "{kind:?} missing from the palette in {look:?}");
                }
            }
        }
    }

    #[test]
    fn kinds_list_is_complete_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for kind in CommandKind::ALL {
            assert!(seen.insert(kind), "{kind:?} listed twice");
        }
    }

    #[test]
    fn start_and_stop_follow_the_sender() {
        let mut snapshot = rich_snapshot();
        snapshot.ui.sender.running = false;
        let labels: Vec<_> = palette_entries(&snapshot, LookId::CommandCentre).into_iter().map(|e| e.label).collect();
        assert!(labels.contains(&"Start sending".to_owned()));
        assert!(!labels.contains(&"Stop sending".to_owned()));
        assert!(!labels.iter().any(|l| l.to_lowercase().ends_with("mute the stream")), "mute needs a running sender");
        snapshot.ui.sender.running = true;
        let labels: Vec<_> = palette_entries(&snapshot, LookId::CommandCentre).into_iter().map(|e| e.label).collect();
        assert!(labels.contains(&"Stop sending".to_owned()));
        assert!(labels.contains(&"Mute the stream".to_owned()));
    }

    #[test]
    fn the_bridge_is_the_default_pick_and_checked() {
        let snapshot = rich_snapshot();
        assert_eq!(selected_device(&snapshot).as_deref(), Some("iPhone (Mac Audio Bridge)"));
        let entries = palette_entries(&snapshot, LookId::CommandCentre);
        let checked: Vec<_> = entries.iter().filter(|e| e.checked && e.label.starts_with("Send from")).collect();
        assert_eq!(checked.len(), 1);
        assert_eq!(checked[0].command, Command::SetSendDevice(Some("iPhone (Mac Audio Bridge)".into())));
    }

    #[test]
    fn default_input_chosen_on_purpose_wins_over_the_bridge() {
        let mut snapshot = rich_snapshot();
        snapshot.ui.settings.sender_default_input = true;
        assert_eq!(selected_device(&snapshot), None);
    }

    #[test]
    fn filtering_matches_every_word_in_any_field() {
        let entries = palette_entries(&rich_snapshot(), LookId::CommandCentre);
        let hits: Vec<_> = filter_entries(&entries, "quality opus").into_iter().map(|e| e.label.clone()).collect();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|l| l.starts_with("Quality")));
        assert_eq!(filter_entries(&entries, "").len(), entries.len());
        assert!(filter_entries(&entries, "zzzz-no-such").is_empty());
        // Keywords count: "codec" is no label word.
        assert!(!filter_entries(&entries, "codec").is_empty());
    }

    #[test]
    fn driver_entries_follow_the_driver_state() {
        let mut snapshot = rich_snapshot();
        snapshot.driver.can_install = false;
        snapshot.driver.can_remove = false;
        let entries = palette_entries(&snapshot, LookId::CommandCentre);
        assert!(!entries.iter().any(|e| e.group == "Driver"));
        snapshot.driver.state = DriverState::Outdated;
        snapshot.driver.can_install = true;
        snapshot.driver.bundled = Some("2.0".into());
        let entries = palette_entries(&snapshot, LookId::CommandCentre);
        assert!(entries.iter().any(|e| e.label == "Update the audio driver to 2.0"));
    }

    #[test]
    fn every_group_is_in_the_group_order() {
        for e in palette_entries(&rich_snapshot(), LookId::PlainList) {
            assert!(GROUP_ORDER.contains(&e.group), "{}", e.group);
        }
    }

    #[test]
    fn every_look_can_be_switched_to_and_the_current_one_is_checked() {
        for current in LookId::ALL {
            let entries = palette_entries(&rich_snapshot(), current);
            for look in LookId::ALL {
                let e = entries.iter().find(|e| e.command == Command::SwitchLook(look)).expect("switch entry");
                assert_eq!(e.checked, look == current);
            }
        }
    }

    #[test]
    fn targets_split_backend_shell_and_look() {
        assert_eq!(Command::StartSending.target(), Target::Backend);
        assert_eq!(Command::InstallDriver.target(), Target::Backend);
        assert_eq!(Command::SwitchLook(LookId::PlainList).target(), Target::Shell);
        assert_eq!(Command::Navigate(Area::Send).target(), Target::Look);
    }
}
