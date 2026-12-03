//! Stand-ins for per-app audio and handoff in `--demo` runs and the UI
//! tests: plain data in memory. No Core Audio tap, no keychain, no
//! Bluetooth radio, no Bonjour; nothing is ever disconnected.

use std::sync::{Mutex, MutexGuard};

use suite_desktop_core::apps::{AppRow, AppsView, EqPreset, PresetOption};
use suite_desktop_core::handoff::{ActionView, ActivityView, ComputerChoice, ComputerView, DeviceView, PeersView};

use crate::core::apps_area::AppAction;
use crate::core::devices_area::HandoffAction;
use crate::core::services::{AppsControl, HandoffControl, Services};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Two apps that played: one processed with an EQ, one a headset output
/// refused (as `app-audio` does, before any tap).
pub struct DemoApps {
    view: Mutex<AppsView>,
}

impl Default for DemoApps {
    fn default() -> Self {
        let presets = EqPreset::ALL.iter().map(|p| PresetOption { id: p.id(), label: p.label() }).collect();
        let app = |key: &str, name: &str, volume: f32, preset: &'static str, error: Option<&str>| AppRow {
            key: key.into(),
            name: name.into(),
            volume,
            muted: false,
            preset,
            playing: true,
            processing: error.is_none() && (volume < 1.0 || preset != "flat"),
            error: error.map(str::to_owned),
        };
        let view = AppsView {
            supported: true,
            notice: None,
            needs_retry: false,
            apps: vec![
                app("com.example.music", "Music Player", 0.7, "bass_boost", None),
                app(
                    "com.example.call",
                    "Video Call",
                    1.0,
                    "flat",
                    Some("Its output is a headset (1 input stream): left alone so the headset stays in its music profile."),
                ),
            ],
            presets,
        };
        Self { view: Mutex::new(view) }
    }
}

impl AppsControl for DemoApps {
    fn view(&self) -> AppsView {
        lock(&self.view).clone()
    }

    fn run(&self, action: &AppAction) -> Result<AppsView, String> {
        let mut view = lock(&self.view);
        fn app<'a>(apps: &'a mut [AppRow], key: &str) -> Result<&'a mut AppRow, String> {
            apps.iter_mut().find(|a| a.key == key).ok_or_else(|| format!("no app \"{key}\""))
        }
        match action {
            AppAction::SetVolume { key, volume, .. } => app(&mut view.apps, key)?.volume = volume.clamp(0.0, 1.0),
            AppAction::SetMuted { key, muted, .. } => app(&mut view.apps, key)?.muted = *muted,
            AppAction::SetPreset { key, preset, .. } => {
                let preset = EqPreset::from_id(preset).ok_or_else(|| format!("unknown preset \"{preset}\""))?;
                app(&mut view.apps, key)?.preset = preset.id();
            }
            AppAction::Reset { key, .. } => {
                let row = app(&mut view.apps, key)?;
                row.volume = 1.0;
                row.muted = false;
                row.preset = "flat";
            }
            AppAction::Retry => {
                view.notice = None;
                view.needs_retry = false;
            }
        }
        for row in view.apps.iter_mut().filter(|a| a.error.is_none()) {
            row.processing = row.muted || row.volume < 1.0 || row.preset != "flat";
        }
        Ok(view.clone())
    }

    fn shutdown(&self) {}
}

/// Placeholder ids and a documentation-range Bluetooth address.
const OTHER_MAC: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEADPHONES: &str = "00:00:5e:00:53:02";

/// Handoff, off at start. On: one paired Mac, headphones here that can
/// move there, another Mac showing a code.
#[derive(Default)]
pub struct DemoHandoff {
    view: Mutex<PeersView>,
}

impl DemoHandoff {
    fn ready(view: &mut PeersView) {
        view.ready = true;
        view.status = "Ready as \"Demo Mac\"".into();
        view.this_computer = Some("Demo Mac".into());
        view.joinable = vec![ComputerChoice { id: "cc".repeat(16), name: "Test Mac (3)".into() }];
        if view.computers.is_empty() {
            view.computers = vec![ComputerView { id: OTHER_MAC.into(), name: "Test Mac (2)".into(), state: "online", detail: String::new() }];
        }
        Self::place(view, true);
    }

    fn place(view: &mut PeersView, here: bool) {
        let paired = !view.computers.is_empty();
        let actions = match (paired, here) {
            (false, _) => Vec::new(),
            (true, true) => vec![ActionView { label: "Move to Test Mac (2)".into(), computer: OTHER_MAC.into(), plan: "give" }],
            (true, false) => vec![ActionView { label: "Bring here from Test Mac (2)".into(), computer: OTHER_MAC.into(), plan: "take" }],
        };
        view.devices = vec![DeviceView {
            address: HEADPHONES.into(),
            name: "Test Headphones".into(),
            kind: "audio",
            here,
            location: if here { "Here".into() } else { "On Test Mac (2)".into() },
            busy: false,
            actions,
        }];
    }
}

impl HandoffControl for DemoHandoff {
    fn view(&self) -> PeersView {
        lock(&self.view).clone()
    }

    fn run(&self, action: &HandoffAction) -> Result<PeersView, String> {
        let mut view = lock(&self.view);
        if !matches!(action, HandoffAction::SetEnabled(_)) && !view.ready {
            return Err("Handoff between Macs is off".into());
        }
        match action {
            HandoffAction::SetEnabled(true) => {
                view.enabled = true;
                Self::ready(&mut view);
            }
            HandoffAction::SetEnabled(false) => *view = PeersView::default(),
            HandoffAction::StartPairing => {
                view.pairing_code = Some("123 456".into());
                view.pairing_seconds = 120;
            }
            HandoffAction::CancelPairing => {
                view.pairing_code = None;
                view.pairing_seconds = 0;
            }
            HandoffAction::Join { code, .. } => {
                let digits: String = code.as_deref().unwrap_or_default().chars().filter(char::is_ascii_digit).collect();
                if digits.len() != 6 {
                    return Err("The code is six digits.".into());
                }
                let joined = view.joinable.pop().ok_or("No Mac is showing a pairing code.")?;
                view.computers.push(ComputerView { id: joined.id, name: joined.name, state: "online", detail: String::new() });
            }
            HandoffAction::Move { plan, device, label, .. } => {
                let here = plan == "take";
                Self::place(&mut view, here);
                view.activity.insert(0, ActivityView { text: format!("{device}: {label} done"), state: "ok" });
            }
            HandoffAction::Forget { computer, .. } => {
                view.computers.retain(|c| &c.id != computer);
                let here = view.devices.first().is_none_or(|d| d.here);
                Self::place(&mut view, here);
            }
            HandoffAction::Refresh => {}
        }
        Ok(view.clone())
    }

    fn shutdown(&self) {}
}

pub fn services() -> Services {
    Services { apps: Box::new(DemoApps::default()), handoff: Box::new(DemoHandoff::default()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_apps_change_and_reset() {
        let apps = DemoApps::default();
        let key = "com.example.music".to_owned();
        let name = "Music Player".to_owned();
        let v = apps.run(&AppAction::SetVolume { key: key.clone(), name: name.clone(), volume: 2.0 }).unwrap();
        assert_eq!(v.apps[0].volume, 1.0);
        assert!(apps.run(&AppAction::SetPreset { key: key.clone(), name: name.clone(), preset: "nope".into() }).is_err());
        let v = apps.run(&AppAction::Reset { key, name }).unwrap();
        assert!(!v.apps[0].processing, "neutral again: not touched");
        assert!(v.apps[1].error.is_some(), "the refused headset app stays refused");
    }

    #[test]
    fn demo_handoff_pairs_moves_and_forgets() {
        let h = DemoHandoff::default();
        assert!(h.run(&HandoffAction::StartPairing).is_err(), "off: refused");
        let v = h.run(&HandoffAction::SetEnabled(true)).unwrap();
        assert!(v.ready);
        assert_eq!(v.devices[0].actions[0].plan, "give");
        assert!(h.run(&HandoffAction::Join { code: Some("12".into()), computer: None, name: None }).is_err());
        let v = h.run(&HandoffAction::Join { code: Some("123 456".into()), computer: None, name: None }).unwrap();
        assert_eq!(v.computers.len(), 2);
        let mv = HandoffAction::Move {
            address: HEADPHONES.into(),
            device: "Test Headphones".into(),
            computer: OTHER_MAC.into(),
            plan: "give".into(),
            label: "Move to Test Mac (2)".into(),
        };
        let v = h.run(&mv).unwrap();
        assert!(!v.devices[0].here);
        assert_eq!(v.activity[0].state, "ok");
        let v = h.run(&HandoffAction::Forget { computer: OTHER_MAC.into(), name: "Test Mac (2)".into() }).unwrap();
        assert!(v.computers.iter().all(|c| c.id != OTHER_MAC));
        assert!(!h.run(&HandoffAction::SetEnabled(false)).unwrap().enabled);
    }
}
