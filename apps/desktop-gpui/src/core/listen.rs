//! The Listen area (Receive): play another Mac's stream on this Mac. The
//! view model, its palette entries, its fallback rows and its feed lines,
//! all from `UiState::receiver`. Every look renders [`listen_vm`]; the core
//! commands are `AppCore::start_receiving`, `stop_receiving`,
//! `set_latency` and `set_receiver_volume`.

use crate::core::activity::{draft, ActivityFeed};
use crate::core::command::{entry, Area, Command, CommandKind, PaletteEntry};
use crate::core::fallback::{change_in_palette, row, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::{OptionVm, Snapshot};

/// The palette group of this area.
pub const GROUP: &str = "Listen";

/// One Mac that streams on the network.
#[derive(Clone, Debug, PartialEq)]
pub struct MacVm {
    pub name: String,
    /// "this Mac", or "not found now" for the saved Mac while it is away.
    pub note: Option<&'static str>,
    /// The receiver plays (or connects to) this Mac.
    pub current: bool,
    /// "Play here", "Play here instead" or "Stop".
    pub action_label: &'static str,
    pub action: Command,
}

/// The Listen area.
#[derive(Clone, Debug, PartialEq)]
pub struct ListenVm {
    pub running: bool,
    pub status: Status,
    pub headline: String,
    pub detail: String,
    /// What the receiver reports beyond the headline (a failed output, ...).
    pub note: Option<String>,
    pub macs: Vec<MacVm>,
    /// Shown instead of the list while no Mac is found.
    pub empty_text: &'static str,
    pub latencies: Vec<OptionVm>,
    /// 0 ..= 100.
    pub volume_percent: u8,
    /// The status bar and the sidebar's "Running now" line.
    pub short: &'static str,
}

fn mac_name(mac: Option<&str>) -> String {
    mac.unwrap_or("a Mac").to_owned()
}

pub fn listen_vm(snapshot: &Snapshot) -> ListenVm {
    let ui = &snapshot.ui;
    let r = &ui.receiver;
    let mac = r.mac.as_deref();
    let (status, headline, detail, short) = if !r.running {
        (
            Status::Off,
            "Not playing".to_owned(),
            "Pick a Mac to play here.".to_owned(),
            "Off",
        )
    } else if !r.connected {
        (
            Status::Progress,
            format!("Connecting to {}", mac_name(mac)),
            String::new(),
            "Connecting",
        )
    } else if r.streaming_here {
        let latency = r
            .latency_ms
            .map(|ms| format!(" · {ms:.0} ms"))
            .unwrap_or_default();
        let output = r
            .output_device
            .clone()
            .unwrap_or_else(|| "no output".into());
        if r.receiving {
            (
                Status::Ok,
                format!("Playing {}", mac_name(mac)),
                format!("{output}{latency}"),
                "Playing",
            )
        } else {
            (
                Status::Attention,
                format!("Playing {}", mac_name(mac)),
                format!("{output}{latency} · no audio arriving"),
                "No audio",
            )
        }
    } else if r.mac_playing {
        (
            Status::Attention,
            format!("Connected to {}", mac_name(mac)),
            "The Mac streams elsewhere.".to_owned(),
            "Connected",
        )
    } else {
        (
            Status::Progress,
            format!("Connected to {}", mac_name(mac)),
            "Waiting for the Mac to stream here.".to_owned(),
            "Connected",
        )
    };

    let action = |name: &str| -> (&'static str, Command) {
        if r.running && mac == Some(name) {
            ("Stop", Command::StopListening)
        } else if r.running {
            (
                "Play here instead",
                Command::StartListening(name.to_owned()),
            )
        } else {
            ("Play here", Command::StartListening(name.to_owned()))
        }
    };
    let mut macs: Vec<MacVm> = r
        .macs
        .iter()
        .map(|m| {
            let (action_label, action) = action(&m.name);
            MacVm {
                name: m.name.clone(),
                note: m.this_computer.then_some("this Mac"),
                current: r.running && mac == Some(m.name.as_str()),
                action_label,
                action,
            }
        })
        .collect();
    // The saved (or playing) Mac stays listed while it is away.
    if let Some(saved) = mac.filter(|name| !r.macs.iter().any(|m| m.name == *name)) {
        let (action_label, action) = action(saved);
        macs.push(MacVm {
            name: saved.to_owned(),
            note: Some("not found now"),
            current: r.running,
            action_label,
            action,
        });
    }

    let latencies = ui
        .latencies
        .iter()
        .map(|choice| OptionVm {
            label: choice.label.clone(),
            note: None,
            selected: r.latency == choice.value,
            command: Command::SetListenLatency(choice.value.clone()),
        })
        .collect();

    ListenVm {
        running: r.running,
        status,
        headline,
        detail,
        note: r.note.clone().filter(|n| !n.trim().is_empty()),
        macs,
        empty_text: "Looking for Macs… Macs running Audio Suite on this network show here.",
        latencies,
        volume_percent: (r.volume.clamp(0.0, 1.0) * 100.0).round() as u8,
        short,
    }
}

/// The volumes the palette offers.
pub const VOLUME_STEPS: [u8; 5] = [0, 25, 50, 75, 100];

pub fn palette_entries(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let vm = listen_vm(snapshot);
    for mac in &vm.macs {
        let label = match &mac.action {
            Command::StopListening => format!("Stop playing {}", mac.name),
            _ => format!("Play {} here", mac.name),
        };
        out.push(
            entry(mac.action.clone(), GROUP, label)
                .keywords(&["listen", "receive", "mac", "play"])
                .checked(mac.current),
        );
    }
    if vm.running {
        out.push(
            entry(Command::StopListening, GROUP, "Stop listening")
                .keywords(&["receive", "stop", "off"]),
        );
    }
    for latency in &vm.latencies {
        out.push(
            entry(
                latency.command.clone(),
                GROUP,
                format!("Listen latency: {}", latency.label),
            )
            .keywords(&["buffer", "delay", "jitter", "receive"])
            .checked(latency.selected),
        );
    }
    for percent in VOLUME_STEPS {
        out.push(
            entry(
                Command::SetListenVolume(f32::from(percent) / 100.0),
                GROUP,
                format!("Listen volume: {percent} %"),
            )
            .keywords(&["level", "loudness", "receive"])
            .checked(vm.volume_percent == percent),
        );
    }
}

/// The area a failed Listen command belongs to.
pub fn area_of(command: &Command) -> Option<Area> {
    matches!(
        command.kind(),
        CommandKind::StartListening
            | CommandKind::StopListening
            | CommandKind::SetListenLatency
            | CommandKind::SetListenVolume
    )
    .then_some(Area::Receive)
}

pub fn fallback_section(snapshot: &Snapshot) -> FallbackSection {
    let vm = listen_vm(snapshot);
    let mut status_row = row(
        "listen",
        Area::Receive,
        vm.status,
        vm.headline.clone(),
        vm.detail.clone(),
    );
    if vm.running {
        status_row = status_row.action("Stop", Command::StopListening);
    }
    let mut rows = vec![status_row];
    if let Some(note) = &vm.note {
        rows.push(row(
            "listen-note",
            Area::Receive,
            Status::Attention,
            note.clone(),
            "",
        ));
    }
    if vm.macs.is_empty() {
        rows.push(row(
            "listen-empty",
            Area::Receive,
            Status::Off,
            "No Mac found yet",
            vm.empty_text,
        ));
    }
    for (i, mac) in vm.macs.iter().enumerate() {
        let status = if mac.current { vm.status } else { Status::Info };
        rows.push(
            row(
                format!("listen-mac-{i}"),
                Area::Receive,
                status,
                mac.name.clone(),
                mac.note.unwrap_or_default(),
            )
            .action(mac.action_label, mac.action.clone()),
        );
    }
    let (change, palette) = change_in_palette();
    let latency = vm
        .latencies
        .iter()
        .find(|l| l.selected)
        .map(|l| l.label.clone())
        .unwrap_or_default();
    rows.push(
        row(
            "listen-latency",
            Area::Receive,
            Status::Info,
            format!("Latency: {latency}"),
            "A running receiver restarts.",
        )
        .action(change.clone(), palette.clone()),
    );
    rows.push(
        row(
            "listen-volume",
            Area::Receive,
            Status::Info,
            format!("Listen volume: {} %", vm.volume_percent),
            "",
        )
        .action(change, palette),
    );
    FallbackSection {
        id: "listen",
        title: "Listen",
        rows,
    }
}

/// Lasting Listen conditions (the receiver's note; the Mac streams here
/// but no audio arrives for two polls in a row) and the connected-but-not-
/// here transition. The receiver's start, stop and first audio are in the
/// shared diff.
pub fn observe(feed: &mut ActivityFeed, previous: Option<&Snapshot>, next: &Snapshot, at: f64) {
    let r = &next.ui.receiver;
    let note = r.note.clone().filter(|n| r.running && !n.trim().is_empty());
    let note_before = previous
        .and_then(|p| p.ui.receiver.note.clone())
        .filter(|_| previous.is_some_and(|p| p.ui.receiver.running));
    match &note {
        Some(note) if note_before.as_ref() != Some(note) => feed.push(
            draft(Status::Attention, Area::Receive, note.clone(), "Listen")
                .key("receiver-note")
                .primary("Show Listen", Command::Navigate(Area::Receive)),
            at,
        ),
        Some(_) => {}
        None => feed.clear("receiver-note"),
    }

    let silent = |s: &Snapshot| {
        let r = &s.ui.receiver;
        r.running && r.connected && r.streaming_here && !r.receiving
    };
    if silent(next) && previous.is_some_and(silent) {
        if !feed.has_key("listen-no-audio") {
            feed.push(
                draft(
                    Status::Attention,
                    Area::Receive,
                    format!("No audio arriving from {}", mac_name(r.mac.as_deref())),
                    "The Mac streams here, but nothing arrives. Check that both are on the same network.",
                )
                .key("listen-no-audio")
                .primary("Show Listen", Command::Navigate(Area::Receive))
                .secondary("Stop", Command::StopListening),
                at,
            );
        }
    } else if !silent(next) {
        feed.clear("listen-no-audio");
    }

    let Some(previous) = previous else { return };
    let before = &previous.ui.receiver;
    let elsewhere =
        |r: &suite_desktop_core::model::ReceiverView| r.running && r.connected && !r.streaming_here;
    if elsewhere(r) && !elsewhere(before) {
        let vm = listen_vm(next);
        feed.push(
            draft(vm.status, Area::Receive, vm.headline, vm.detail).key("receiver"),
            at,
        );
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;
    use suite_desktop_core::model::MacEntry;

    /// Two Macs on the network, one of them this computer.
    pub fn listen_snapshot() -> Snapshot {
        let mut s = rich_snapshot();
        s.ui.receiver.macs = vec![
            MacEntry {
                name: "Test Mac (2)".into(),
                this_computer: false,
            },
            MacEntry {
                name: "Test Mac (1)".into(),
                this_computer: true,
            },
        ];
        s.ui.receiver.latency = "balanced".into();
        s.ui.receiver.volume = 0.5;
        s
    }

    /// The receiver plays "Test Mac (2)" here.
    pub fn playing_snapshot() -> Snapshot {
        let mut s = listen_snapshot();
        let r = &mut s.ui.receiver;
        r.running = true;
        r.mac = Some("Test Mac (2)".into());
        r.connected = true;
        r.streaming_here = true;
        r.receiving = true;
        r.mac_playing = true;
        r.output_device = Some("Built-in Speakers".into());
        r.latency_ms = Some(61.4);
        s
    }

    #[test]
    fn stopped_lists_the_macs_with_play_here() {
        let vm = listen_vm(&listen_snapshot());
        assert_eq!(
            (vm.status, vm.headline.as_str()),
            (Status::Off, "Not playing")
        );
        assert_eq!(vm.macs.len(), 2);
        assert_eq!(
            vm.macs[0].action,
            Command::StartListening("Test Mac (2)".into())
        );
        assert_eq!(vm.macs[0].action_label, "Play here");
        assert_eq!(vm.macs[1].note, Some("this Mac"));
        assert_eq!(vm.volume_percent, 50);
        assert_eq!(vm.latencies.iter().filter(|l| l.selected).count(), 1);
    }

    #[test]
    fn playing_shows_output_and_latency_and_offers_stop_or_switch() {
        let vm = listen_vm(&playing_snapshot());
        assert_eq!(
            (vm.status, vm.headline.as_str()),
            (Status::Ok, "Playing Test Mac (2)")
        );
        assert_eq!(vm.detail, "Built-in Speakers · 61 ms");
        assert!(vm.macs[0].current);
        assert_eq!(vm.macs[0].action, Command::StopListening);
        assert_eq!(vm.macs[1].action_label, "Play here instead");
    }

    #[test]
    fn the_receiver_states_follow_the_tauri_window() {
        let mut s = playing_snapshot();
        s.ui.receiver.receiving = false;
        let vm = listen_vm(&s);
        assert_eq!(vm.status, Status::Attention);
        assert!(vm.detail.ends_with("no audio arriving"));
        s.ui.receiver.streaming_here = false;
        assert_eq!(listen_vm(&s).detail, "The Mac streams elsewhere.");
        s.ui.receiver.mac_playing = false;
        let vm = listen_vm(&s);
        assert_eq!(
            (vm.status, vm.detail.as_str()),
            (Status::Progress, "Waiting for the Mac to stream here.")
        );
        s.ui.receiver.connected = false;
        assert_eq!(listen_vm(&s).headline, "Connecting to Test Mac (2)");
    }

    #[test]
    fn a_saved_mac_that_is_away_stays_listed() {
        let mut s = listen_snapshot();
        s.ui.receiver.mac = Some("Away Mac".into());
        let vm = listen_vm(&s);
        let away = vm.macs.iter().find(|m| m.name == "Away Mac").unwrap();
        assert_eq!(away.note, Some("not found now"));
        assert_eq!(away.action, Command::StartListening("Away Mac".into()));
        s.ui.receiver.macs.clear();
        s.ui.receiver.mac = None;
        assert!(listen_vm(&s).macs.is_empty());
    }

    #[test]
    fn palette_offers_every_mac_latency_and_volume() {
        let mut out = Vec::new();
        palette_entries(&playing_snapshot(), &mut out);
        let labels: Vec<_> = out.iter().map(|e| e.label.as_str()).collect();
        assert!(labels.contains(&"Stop playing Test Mac (2)"));
        assert!(labels.contains(&"Play Test Mac (1) here"));
        assert!(labels.contains(&"Stop listening"));
        assert_eq!(
            out.iter()
                .filter(|e| e.label.starts_with("Listen latency") && e.checked)
                .count(),
            1
        );
        assert!(out
            .iter()
            .any(|e| e.label == "Listen volume: 50 %" && e.checked));
        assert!(out.iter().all(|e| e.group == GROUP));
    }

    #[test]
    fn rows_carry_the_actions() {
        let section = fallback_section(&playing_snapshot());
        assert_eq!(section.rows[0].actions[0].1, Command::StopListening);
        let mac = section
            .rows
            .iter()
            .find(|r| r.id == "listen-mac-1")
            .unwrap();
        assert_eq!(
            mac.actions[0],
            (
                "Play here instead".to_owned(),
                Command::StartListening("Test Mac (1)".into())
            )
        );
        let mut empty = rich_snapshot();
        empty.ui.receiver.macs.clear();
        assert!(fallback_section(&empty)
            .rows
            .iter()
            .any(|r| r.id == "listen-empty"));
    }

    #[test]
    fn feed_reports_the_note_and_silence_until_they_end() {
        let mut feed = ActivityFeed::new();
        let mut s = playing_snapshot();
        s.ui.receiver.note = Some("The output device is gone.".into());
        observe(&mut feed, None, &s, 0.0);
        assert_eq!(feed.events()[0].title, "The output device is gone.");
        observe(&mut feed, Some(&s.clone()), &s, 1.0);
        assert_eq!(feed.events().len(), 1, "a lasting note is reported once");

        let mut silent = s.clone();
        silent.ui.receiver.note = None;
        silent.ui.receiver.receiving = false;
        observe(&mut feed, Some(&s), &silent, 2.0);
        assert!(!feed.has_key("receiver-note"), "the note ended");
        assert!(
            !feed.has_key("listen-no-audio"),
            "one silent poll is not reported"
        );
        observe(&mut feed, Some(&silent.clone()), &silent, 3.0);
        assert!(feed.has_key("listen-no-audio"));
        observe(&mut feed, Some(&silent), &playing_snapshot(), 4.0);
        assert!(!feed.has_key("listen-no-audio"), "audio arrives again");
    }

    #[test]
    fn feed_says_when_the_mac_streams_elsewhere() {
        let mut feed = ActivityFeed::new();
        let mut s = playing_snapshot();
        s.ui.receiver.connected = false;
        let mut elsewhere = playing_snapshot();
        elsewhere.ui.receiver.streaming_here = false;
        observe(&mut feed, Some(&s), &elsewhere, 1.0);
        assert_eq!(feed.events()[0].title, "Connected to Test Mac (2)");
        assert_eq!(feed.events()[0].detail, "The Mac streams elsewhere.");
    }

    #[test]
    fn failures_land_in_listen() {
        assert_eq!(area_of(&Command::StopListening), Some(Area::Receive));
        assert_eq!(area_of(&Command::StartSending), None);
    }
}
