//! The Apps area: volume, mute and EQ preset for each app that played
//! (`app-audio` through `suite_desktop_core::apps`). Its actions, their
//! palette entries, the view model both looks draw and the list-fallback
//! rows. An app left at 100 % and Flat is not touched.

use crate::core::command::{entry, Area, Command, PaletteEntry};
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::{OptionVm, Snapshot};

/// One per-app action. `key` is the app's settings key (bundle id).
#[derive(Clone, Debug, PartialEq)]
pub enum AppAction {
    /// 0.0 ..= 1.0.
    SetVolume { key: String, name: String, volume: f32 },
    SetMuted { key: String, name: String, muted: bool },
    /// An EQ preset id.
    SetPreset { key: String, name: String, preset: String },
    /// Back to 100 % and Flat.
    Reset { key: String, name: String },
    /// Start the stage again after a system or permission failure.
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppActionKind {
    SetVolume,
    SetMuted,
    SetPreset,
    Reset,
    Retry,
}

impl AppActionKind {
    pub const ALL: [AppActionKind; 5] =
        [AppActionKind::SetVolume, AppActionKind::SetMuted, AppActionKind::SetPreset, AppActionKind::Reset, AppActionKind::Retry];
}

impl AppAction {
    pub fn kind(&self) -> AppActionKind {
        match self {
            AppAction::SetVolume { .. } => AppActionKind::SetVolume,
            AppAction::SetMuted { .. } => AppActionKind::SetMuted,
            AppAction::SetPreset { .. } => AppActionKind::SetPreset,
            AppAction::Reset { .. } => AppActionKind::Reset,
            AppAction::Retry => AppActionKind::Retry,
        }
    }

    pub fn title(&self) -> String {
        match self {
            AppAction::SetVolume { name, volume, .. } => format!("{name}: volume {} %", (volume * 100.0).round()),
            AppAction::SetMuted { name, muted: true, .. } => format!("Mute {name}"),
            AppAction::SetMuted { name, muted: false, .. } => format!("Unmute {name}"),
            AppAction::SetPreset { name, preset, .. } => format!("{name}: EQ {}", preset_label(preset)),
            AppAction::Reset { name, .. } => format!("Reset {name} to 100 % and Flat"),
            AppAction::Retry => "Retry per-app audio".into(),
        }
    }
}

fn preset_label(id: &str) -> String {
    suite_desktop_core::apps::EqPreset::from_id(id).map_or_else(|| id.to_owned(), |p| p.label().to_owned())
}

/// The volume steps the palette offers.
pub const VOLUME_STEPS: [u8; 5] = [0, 25, 50, 75, 100];

/// One app.
#[derive(Clone, Debug, PartialEq)]
pub struct AppVm {
    pub playing: bool,
    pub key: String,
    pub name: String,
    pub status: Status,
    /// "Processed", "Playing", "Silent" or "Not processed".
    pub state: &'static str,
    /// 0 ..= 100.
    pub volume_percent: u8,
    pub muted: bool,
    pub preset: String,
    pub presets: Vec<OptionVm>,
    /// Neither muted, nor below 100 %, nor an EQ: nothing to reset.
    pub neutral: bool,
    pub error: Option<String>,
    pub mute: Command,
    pub reset: Command,
}

impl AppVm {
    /// What runs for a volume in percent (a slider's release).
    pub fn volume_command(&self, percent: f32) -> Command {
        Command::App(AppAction::SetVolume { key: self.key.clone(), name: self.name.clone(), volume: (percent / 100.0).clamp(0.0, 1.0) })
    }
}

/// The Apps area.
#[derive(Clone, Debug, PartialEq)]
pub struct AppsVm {
    /// False where per-app audio does not exist (the area says so).
    pub supported: bool,
    /// A message for the whole area (permission hint, system or save error).
    pub notice: Option<String>,
    pub retry: Option<Command>,
    pub apps: Vec<AppVm>,
}

pub const INTRO: &str = "Volume and EQ for each app. An app left at 100 % and Flat is not touched.";
/// The part of [`INTRO`] the form shows: the area's header already says
/// "Volume and EQ for each app." ([`crate::core::command::Area::subtitle`]).
pub const NOTE: &str = "An app left at 100 % and Flat is not touched.";
pub const EMPTY: &str = "No app has played audio yet.";
pub const UNSUPPORTED: &str = "Per-app volume needs macOS 14.2 or later.";

pub fn apps_vm(snapshot: &Snapshot) -> AppsVm {
    let view = &snapshot.apps;
    let apps = view
        .apps
        .iter()
        .map(|app| {
            let percent = (app.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
            let (status, state) = if app.error.is_some() {
                (Status::Problem, "Not processed")
            } else if app.processing {
                (Status::Ok, "Processed")
            } else if app.playing {
                (Status::Info, "Playing")
            } else {
                (Status::Off, "Silent")
            };
            let presets = view
                .presets
                .iter()
                .map(|p| OptionVm {
                    label: p.label.to_owned(),
                    note: None,
                    selected: p.id == app.preset,
                    command: Command::App(AppAction::SetPreset { key: app.key.clone(), name: app.name.clone(), preset: p.id.to_owned() }),
                })
                .collect();
            AppVm {
                playing: app.playing,
                key: app.key.clone(),
                name: app.name.clone(),
                status,
                state,
                volume_percent: percent,
                muted: app.muted,
                preset: preset_label(app.preset),
                presets,
                neutral: !app.muted && app.preset == "flat" && percent >= 100,
                error: app.error.clone(),
                mute: Command::App(AppAction::SetMuted { key: app.key.clone(), name: app.name.clone(), muted: !app.muted }),
                reset: Command::App(AppAction::Reset { key: app.key.clone(), name: app.name.clone() }),
            }
        })
        .collect();
    AppsVm {
        supported: view.supported,
        notice: view.notice.clone(),
        retry: view.needs_retry.then_some(Command::App(AppAction::Retry)),
        apps,
    }
}

/// The palette's "Apps" entries.
pub fn palette(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let vm = apps_vm(snapshot);
    if let Some(retry) = vm.retry {
        out.push(entry(retry, "Apps", "Retry per-app audio").keywords(&["apps", "again"]));
    }
    for app in &vm.apps {
        out.push(entry(app.mute.clone(), "Apps", if app.muted { format!("Unmute {}", app.name) } else { format!("Mute {}", app.name) }).keywords(&["app", "silence", "sound"]));
        for percent in VOLUME_STEPS {
            out.push(
                entry(app.volume_command(f32::from(percent)), "Apps", format!("{}: volume {percent} %", app.name))
                    .keywords(&["app", "level", "loudness"])
                    .checked(app.volume_percent == percent),
            );
        }
        for preset in &app.presets {
            out.push(
                entry(preset.command.clone(), "Apps", format!("{}: EQ {}", app.name, preset.label))
                    .keywords(&["app", "equalizer", "preset", "bass", "treble"])
                    .checked(preset.selected),
            );
        }
        if !app.neutral {
            out.push(entry(app.reset.clone(), "Apps", format!("Reset {} to 100 % and Flat", app.name)).keywords(&["app", "default"]));
        }
    }
}

/// The Apps rows of the list fallback.
pub fn fallback(snapshot: &Snapshot, change: &(String, Command)) -> FallbackSection {
    let vm = apps_vm(snapshot);
    let mut rows = Vec::new();
    let row = |id: String, status, title: String, detail: String| FallbackRow { id, area: Area::Apps, status, title, detail, actions: Vec::new() };
    if !vm.supported {
        rows.push(row("apps-unsupported".into(), Status::Off, "Per-app volume: not available".into(), vm.notice.clone().unwrap_or_else(|| UNSUPPORTED.into())));
    } else {
        if let Some(notice) = &vm.notice {
            let mut r = row("apps-notice".into(), Status::Attention, "Per-app audio".into(), notice.clone());
            if let Some(retry) = &vm.retry {
                r.actions.push(("Retry".into(), retry.clone()));
            }
            rows.push(r);
        }
        if vm.apps.is_empty() {
            rows.push(row("apps-empty".into(), Status::Info, EMPTY.into(), INTRO.into()));
        }
        for app in &vm.apps {
            let muted = if app.muted { ", muted" } else { "" };
            let detail = match &app.error {
                Some(error) => format!("{} · {error}", app.state),
                None => app.state.to_owned(),
            };
            let mut r = row(format!("app-{}", app.key), app.status, format!("{}: {} %{muted} · EQ {}", app.name, app.volume_percent, app.preset), detail);
            r.actions.push((if app.muted { "Unmute" } else { "Mute" }.into(), app.mute.clone()));
            r.actions.push(change.clone());
            if !app.neutral {
                r.actions.push(("Reset".into(), app.reset.clone()));
            }
            rows.push(r);
        }
    }
    FallbackSection { id: "apps", title: "Apps", rows }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn the_form_does_not_repeat_the_area_header() {
        let subtitle = crate::core::command::Area::Apps.subtitle();
        assert!(!NOTE.contains(subtitle), "the header already says it");
        assert_eq!(INTRO, format!("{subtitle} {NOTE}"), "the empty list's row keeps the whole sentence");
    }

    #[test]
    fn rows_follow_the_app_state() {
        let vm = apps_vm(&rich_snapshot());
        assert!(vm.supported);
        let player = &vm.apps[0];
        assert_eq!((player.status, player.state, player.volume_percent), (Status::Ok, "Processed", 60));
        assert!(!player.neutral, "60 % can be reset");
        assert_eq!(player.presets.iter().filter(|p| p.selected).count(), 1);
        let failed = &vm.apps[1];
        assert_eq!((failed.status, failed.state), (Status::Problem, "Not processed"));
        assert!(failed.error.as_deref().unwrap().contains("headset"), "the refusal reason is shown");
        assert!(failed.neutral);
    }

    #[test]
    fn the_palette_offers_every_app_action_and_retry() {
        let s = rich_snapshot();
        let mut entries = Vec::new();
        palette(&s, &mut entries);
        for kind in AppActionKind::ALL {
            assert!(
                entries.iter().any(|e| matches!(&e.command, Command::App(a) if a.kind() == kind)),
                "{kind:?} is not in the palette"
            );
        }
        let checked: Vec<_> = entries.iter().filter(|e| e.checked && e.label.starts_with("Test Player: volume")).collect();
        assert_eq!(checked.len(), 0, "60 % is no step: nothing checked");
        assert!(entries.iter().any(|e| e.label == "Test Player: EQ Bass boost" && e.checked));
    }

    #[test]
    fn unsupported_and_empty_states_say_so() {
        let mut s = rich_snapshot();
        s.apps = Default::default();
        let section = fallback(&s, &("Change".into(), Command::OpenPalette));
        assert_eq!(section.rows[0].id, "apps-unsupported");
        let mut entries = Vec::new();
        palette(&s, &mut entries);
        assert!(entries.is_empty());
        s.apps.supported = true;
        assert_eq!(fallback(&s, &("Change".into(), Command::OpenPalette)).rows[0].title, EMPTY);
    }

    #[test]
    fn volume_commands_clamp() {
        let vm = apps_vm(&rich_snapshot());
        assert_eq!(
            vm.apps[0].volume_command(150.0),
            Command::App(AppAction::SetVolume { key: vm.apps[0].key.clone(), name: "Test Player".into(), volume: 1.0 })
        );
    }
}
