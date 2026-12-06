//! The list fallback: the whole window as plain sections of rows, each row a
//! status, a title, a detail and its actions. Any look can show it for an
//! area it has no layout of its own for, and the plain-list look is nothing
//! but this list. Built from the same view models as every other look.

use crate::core::activity::ActivityFeed;
use crate::core::{apps_area, devices_area, now_playing, settings_area};
use crate::core::command::{Area, Command};
use crate::core::keymap::{display, shortcut_for};
use crate::core::status::Status;
use crate::core::view_model::{driver_vm, send_vm, Snapshot};

#[derive(Clone, Debug, PartialEq)]
pub struct FallbackRow {
    /// Stable within the list (used as the element id).
    pub id: String,
    pub area: Area,
    pub status: Status,
    pub title: String,
    pub detail: String,
    /// Buttons, in order; the first is the primary one.
    pub actions: Vec<(String, Command)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FallbackSection {
    pub id: &'static str,
    pub title: &'static str,
    pub rows: Vec<FallbackRow>,
}

pub(crate) fn row(id: impl Into<String>, area: Area, status: Status, title: impl Into<String>, detail: impl Into<String>) -> FallbackRow {
    FallbackRow { id: id.into(), area, status, title: title.into(), detail: detail.into(), actions: Vec::new() }
}

impl FallbackRow {
    pub(crate) fn action(mut self, label: impl Into<String>, command: Command) -> Self {
        self.actions.push((label.into(), command));
        self
    }
}

/// "Change… ⌘K": a pick list the plain list leaves to the palette.
pub(crate) fn change_in_palette() -> (String, Command) {
    let keys = shortcut_for(&Command::OpenPalette).map(display).unwrap_or_default();
    (format!("Change… {keys}").trim_end().to_owned(), Command::OpenPalette)
}

/// How many settled events the "Recent" section shows.
pub const RECENT: usize = 5;

pub fn fallback_sections(snapshot: &Snapshot, feed: &ActivityFeed) -> Vec<FallbackSection> {
    let mut sections = Vec::new();

    let needs: Vec<FallbackRow> = feed
        .events()
        .iter()
        .filter(|e| e.status.needs_look() && !e.done)
        .map(|e| {
            let mut r = row(format!("event-{}", e.id), e.area, e.status, e.label(), e.detail.clone());
            r.actions.extend(e.primary.clone());
            r.actions.extend(e.secondary.clone());
            r
        })
        .collect();
    if !needs.is_empty() {
        sections.push(FallbackSection { id: "needs", title: "Needs a look", rows: needs });
    }

    let send = send_vm(snapshot);
    let mut rows = vec![{
        let detail = send.problem.clone().unwrap_or_else(|| send.detail.clone());
        let r = row("send", Area::Send, send.status, send.headline.clone(), detail);
        if send.toggle_enabled { r.action(send.toggle_label.clone(), send.toggle_command.clone()) } else { r }
    }];
    if let Some(p) = crate::core::permission::permission_vm(snapshot) {
        rows.push(
            row("permission", Area::Send, p.status, p.title, p.detail)
                .action(crate::core::permission::OPEN_SETTINGS, p.command),
        );
    }
    if let Some(auto) = &send.automatic {
        let mut r = row("automatic", Area::Send, Status::Info, auto.output_line.clone(), auto.note.clone().unwrap_or_default());
        if auto.can_resume {
            r = r.action("Resume streaming to iPhone", Command::ResumeStreaming);
        }
        rows.push(r);
    }
    if send.follow_supported {
        rows.push(
            row(
                "follow",
                Area::Send,
                if send.follow_note.is_some() { Status::Attention } else { Status::Info },
                format!("Stream automatically when the output is iPhone: {}", if send.follow_on { "on" } else { "off" }),
                send.follow_note.clone().unwrap_or_default(),
            )
            .action(if send.follow_on { "Turn off" } else { "Turn on" }, Command::SetFollowOutput(!send.follow_on)),
        );
    }
    let device = send.devices.iter().find(|d| d.selected).map(|d| d.label.clone()).unwrap_or_default();
    let (label, command) = change_in_palette();
    rows.push(row("send-from", Area::Send, Status::Info, format!("Send from: {device}"), send.device_note).action(label.clone(), command.clone()));
    let to = send.receivers.iter().find(|r| r.selected).map(|r| r.label.clone()).unwrap_or_default();
    rows.push(row("send-to", Area::Send, Status::Info, format!("Stream to: {to}"), "").action(label.clone(), command.clone()));
    let quality = send.qualities.iter().find(|q| q.selected).map(|q| q.label.clone()).unwrap_or_default();
    rows.push(row("quality", Area::Send, Status::Info, format!("Quality: {quality}"), "").action(label, command));
    let mut volume = row(
        "volume",
        Area::Send,
        Status::Info,
        format!("Volume: {} %{}", send.volume_percent, if send.muted { " (muted)" } else { "" }),
        "The phone's own volume buttons work too.",
    );
    if send.can_mute {
        volume = volume.action(if send.muted { "Unmute" } else { "Mute" }, Command::ToggleMute);
    }
    rows.push(volume);
    rows.push(
        row(
            "media",
            Area::Send,
            Status::Info,
            format!("Phone controls this Mac's player: {}", if send.media_control { "on" } else { "off" }),
            send.media_note.clone().unwrap_or_default(),
        )
        .action(if send.media_control { "Turn off" } else { "Turn on" }, Command::SetMediaControl(!send.media_control)),
    );
    rows.push(
        row(
            "stats-log",
            Area::Send,
            Status::Info,
            format!("Stats log: {}", if send.stats_log { "on" } else { "off" }),
            crate::core::view_model::STATS_LOG_HINT,
        )
        .action(if send.stats_log { "Turn off" } else { "Turn on" }, Command::SetStatsLog(!send.stats_log)),
    );
    if let Some(mic) = &send.mic {
        let detail = match &mic.note {
            Some(note) => format!("{} · {note}", mic.text),
            None => mic.text.clone(),
        };
        rows.push(row("mic", Area::Send, mic.status, "Talk through iPhone", detail));
    }
    if !send.stats.is_empty() {
        let line = send.stats.iter().map(|s| format!("{} {}", s.label, s.value)).collect::<Vec<_>>().join(" · ");
        rows.push(row("stats", Area::Send, Status::Info, "Link", line));
    }
    sections.push(FallbackSection { id: "send", title: "Stream", rows });
    sections.extend(now_playing::fallback(snapshot));
    let change = change_in_palette();
    sections.push(apps_area::fallback(snapshot, &change));
    sections.push(devices_area::fallback(snapshot));
    sections.push(settings_area::fallback(snapshot, &change));

    let driver = driver_vm(&snapshot.driver);
    let mut driver_row = row("driver", Area::Settings, driver.status, driver.headline, driver.detail);
    driver_row.actions.extend(driver.primary);
    driver_row.actions.extend(driver.secondary);
    sections.push(crate::core::listen::fallback_section(snapshot));
    sections.push(crate::core::network::fallback_section(snapshot));
    sections.push(FallbackSection { id: "system", title: "This Mac", rows: vec![driver_row] });

    let recent: Vec<FallbackRow> = feed
        .events()
        .iter()
        .filter(|e| !(e.status.needs_look() && !e.done))
        .take(RECENT)
        .map(|e| row(format!("event-{}", e.id), e.area, e.status, e.label(), e.detail.clone()))
        .collect();
    if !recent.is_empty() {
        let mut rows = recent;
        rows[0] = rows[0].clone().action("Mark all done", Command::MarkAllDone);
        if feed.done_count() > 0 {
            rows[0] = rows[0].clone().action("Clear done", Command::ClearDone);
        }
        sections.push(FallbackSection { id: "recent", title: "Recent", rows });
    }

    let later = Area::ALL
        .into_iter()
        .filter(|a| !a.available())
        .map(|a| row(format!("later-{}", a.label().to_lowercase()), a, Status::Off, format!("{}: coming later", a.label()), a.subtitle()))
        .collect();
    sections.push(FallbackSection { id: "later", title: "Not in this window yet", rows: later });
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;
    use std::collections::HashSet;

    #[test]
    fn row_ids_are_unique_and_send_comes_with_its_toggle() {
        let s = rich_snapshot();
        let mut feed = ActivityFeed::new();
        feed.observe(None, &s, 0.0);
        feed.record_error(&Command::StartSending, "busy", 1.0);
        let sections = fallback_sections(&s, &feed);
        let mut ids = HashSet::new();
        for section in &sections {
            for r in &section.rows {
                assert!(ids.insert(r.id.clone()), "duplicate row {}", r.id);
            }
        }
        assert_eq!(sections[0].id, "needs");
        let send = sections.iter().find(|s| s.id == "send").unwrap();
        assert_eq!(send.rows[0].title, "Streaming to Test Phone");
        assert_eq!(send.rows[0].actions[0], ("Stop sending".to_owned(), Command::StopSending));
        assert_eq!(send.rows[1].title, "Send from: iPhone (Mac Audio Bridge)");
        assert_eq!(send.rows[1].actions[0].1, Command::OpenPalette);
        assert!(send.rows[1].actions[0].0.ends_with("⌘K"));
    }

    #[test]
    fn driver_actions_and_later_areas() {
        let s = rich_snapshot();
        let sections = fallback_sections(&s, &ActivityFeed::new());
        let system = sections.iter().find(|s| s.id == "system").unwrap();
        let commands: Vec<_> = system.rows[0].actions.iter().map(|(_, c)| c.clone()).collect();
        assert_eq!(commands, vec![Command::InstallDriver, Command::RemoveDriver]);
        let later = sections.iter().find(|s| s.id == "later").unwrap();
        assert_eq!(later.rows.len(), Area::ALL.iter().filter(|a| !a.available()).count());
        assert!(later.rows.iter().all(|r| r.status == Status::Off));
    }

    #[test]
    fn mute_only_while_sending() {
        let mut s = rich_snapshot();
        s.ui.sender.running = false;
        let sections = fallback_sections(&s, &ActivityFeed::new());
        let send = sections.iter().find(|s| s.id == "send").unwrap();
        let volume = send.rows.iter().find(|r| r.id == "volume").unwrap();
        assert!(volume.actions.is_empty());
        assert!(send.rows.iter().all(|r| r.id != "stats"));
    }
}
