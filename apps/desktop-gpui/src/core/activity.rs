//! The activity feed. `suite-desktop-core` has no event stream; it is
//! polled for its state. The feed is derived here, as a pure diff of two
//! consecutive [`Snapshot`]s plus the errors commands return, so every look
//! shows the same events and the derivation is tested without a window.
//!
//! Conditions that last (driver missing, phone not answering) carry a key:
//! a new event with the same key replaces the old one instead of piling up.
//! An event like one already in the feed (the same status, area and title:
//! the same command failing again) replaces it too and counts the repeats.

use suite_desktop_core::driver::DriverState;
use suite_desktop_core::updater::UpdateState;

use crate::core::command::{Area, Command};
use crate::core::settings_area::PreferenceAction;
use crate::core::status::Status;
use crate::core::view_model::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub struct ActivityEvent {
    pub id: u64,
    /// Replaces an earlier event with the same key.
    pub key: Option<&'static str>,
    pub status: Status,
    pub title: String,
    pub detail: String,
    pub area: Area,
    /// Seconds on the feed's clock when it happened.
    pub at: f64,
    pub done: bool,
    /// How many times it happened (1, or more for repeats merged into it).
    pub count: u32,
    pub primary: Option<(String, Command)>,
    pub secondary: Option<(String, Command)>,
}

impl ActivityEvent {
    /// The title, with the repeats: `… did not work · 3×`.
    pub fn label(&self) -> String {
        if self.count > 1 {
            format!("{} · {}×", self.title, self.count)
        } else {
            self.title.clone()
        }
    }
}

/// How many events are kept; the oldest go first.
pub const CAPACITY: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct ActivityFeed {
    events: Vec<ActivityEvent>,
    next_id: u64,
}

/// What an event looks like before it gets an id and a time.
pub(crate) struct Draft {
    key: Option<&'static str>,
    status: Status,
    title: String,
    detail: String,
    area: Area,
    primary: Option<(String, Command)>,
    secondary: Option<(String, Command)>,
}

pub(crate) fn draft(status: Status, area: Area, title: impl Into<String>, detail: impl Into<String>) -> Draft {
    Draft { key: None, status, title: title.into(), detail: detail.into(), area, primary: None, secondary: None }
}

impl Draft {
    pub(crate) fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }
    pub(crate) fn primary(mut self, label: &str, command: Command) -> Self {
        self.primary = Some((label.to_owned(), command));
        self
    }
    pub(crate) fn secondary(mut self, label: &str, command: Command) -> Self {
        self.secondary = Some((label.to_owned(), command));
        self
    }
}

/// The line under an empty list: never invites to start what already runs.
pub fn empty_hint(sending: bool, keys: &str) -> String {
    if sending {
        "Sending is running. Lines appear here as things change.".to_owned()
    } else {
        format!("Nothing happened yet. Start sending with {keys}.")
    }
}

/// "1 line", "2 lines".
pub fn lines_label(count: usize) -> String {
    format!("{count} {}", if count == 1 { "line" } else { "lines" })
}

/// "1 needs a look", "2 need a look".
pub fn needs_look_label(count: usize) -> String {
    format!("{count} {} a look", if count == 1 { "needs" } else { "need" })
}

impl ActivityFeed {
    pub fn new() -> Self {
        Self::default()
    }

    /// The summary above the list: "3 lines · 1 needs a look".
    pub fn summary(&self) -> String {
        format!("{} · {}", lines_label(self.events.len()), needs_look_label(self.needs_look()))
    }

    /// Newest first.
    pub fn events(&self) -> &[ActivityEvent] {
        &self.events
    }

    pub fn get(&self, id: u64) -> Option<&ActivityEvent> {
        self.events.iter().find(|e| e.id == id)
    }

    /// Events grouped Problem › Needs attention › In progress › OK › Off ›
    /// Info, newest first inside a group.
    pub fn grouped(&self) -> Vec<(Status, Vec<&ActivityEvent>)> {
        Status::ALL
            .into_iter()
            .map(|status| (status, self.events.iter().filter(|e| e.status == status).collect::<Vec<_>>()))
            .filter(|(_, events)| !events.is_empty())
            .collect()
    }

    /// The display order as a flat list of ids (what J/K walk).
    pub fn order(&self) -> Vec<u64> {
        self.grouped().into_iter().flat_map(|(_, events)| events.into_iter().map(|e| e.id)).collect()
    }

    /// Not-done events per status.
    pub fn open_count(&self, status: Status) -> usize {
        self.events.iter().filter(|e| e.status == status && !e.done).count()
    }

    /// Not-done problems and attention items: the "needs a look" badge.
    pub fn needs_look(&self) -> usize {
        self.events.iter().filter(|e| e.status.needs_look() && !e.done).count()
    }

    /// Not-done items that need a look, per area (sidebar badges).
    pub fn needs_look_in(&self, area: Area) -> (usize, Option<Status>) {
        let open: Vec<_> = self.events.iter().filter(|e| e.area == area && e.status.needs_look() && !e.done).collect();
        let worst = open.iter().map(|e| e.status).min();
        (open.len(), worst)
    }

    /// Flips done; false when there is no such event.
    pub fn toggle_done(&mut self, id: u64) -> bool {
        match self.events.iter_mut().find(|e| e.id == id) {
            Some(event) => {
                event.done = !event.done;
                true
            }
            None => false,
        }
    }

    pub fn mark_all_done(&mut self) {
        for event in &mut self.events {
            event.done = true;
        }
    }

    /// Removes the events marked done.
    pub fn clear_done(&mut self) {
        self.events.retain(|e| !e.done);
    }

    /// Events marked done.
    pub fn done_count(&self) -> usize {
        self.events.iter().filter(|e| e.done).count()
    }

    pub(crate) fn push(&mut self, draft: Draft, at: f64) {
        let mut count = 1;
        let mut id = None;
        if let Some(key) = draft.key {
            self.events.retain(|e| e.key != Some(key));
        } else if let Some(i) = self.events.iter().position(|e| e.key.is_none() && e.status == draft.status && e.area == draft.area && e.title == draft.title) {
            // The same thing again: one line, counted, open and on top. It
            // keeps its id, so a selection on it stays.
            let earlier = self.events.remove(i);
            count += earlier.count;
            id = Some(earlier.id);
        }
        let id = id.unwrap_or_else(|| {
            self.next_id += 1;
            self.next_id
        });
        self.events.insert(
            0,
            ActivityEvent {
                id,
                key: draft.key,
                status: draft.status,
                title: draft.title,
                detail: draft.detail,
                area: draft.area,
                at,
                done: false,
                count,
                primary: draft.primary,
                secondary: draft.secondary,
            },
        );
        self.events.truncate(CAPACITY);
    }

    /// Removes the condition `key` (it ended without an event of its own).
    pub(crate) fn clear(&mut self, key: &'static str) {
        self.events.retain(|e| e.key != Some(key));
    }

    /// The condition `key` is in the feed.
    pub(crate) fn has_key(&self, key: &'static str) -> bool {
        self.events.iter().any(|e| e.key == Some(key))
    }


    /// A command that failed, with the core's reason.
    pub fn record_error(&mut self, command: &Command, error: &str, at: f64) {
        let area = command.area();
        self.push(
            draft(Status::Problem, area, format!("{} did not work", command.title()), error.to_owned())
                .primary("Try again", command.clone()),
            at,
        );
    }

    /// Adds the events between `previous` and `next`. With no previous
    /// snapshot (the first poll), only lasting conditions are reported.
    pub fn observe(&mut self, previous: Option<&Snapshot>, next: &Snapshot, at: f64) {
        for draft in diff(previous, next) {
            self.push(draft, at);
        }
        // Conditions that ended quietly.
        if next.send_problem().is_none() {
            self.clear("send-problem");
        }
        if next.ui.save_error.is_none() {
            self.clear("save-error");
        }
        if next.ui.sender.follow_note.is_none() {
            self.clear("follow-note");
        }
        if !released(next) {
            self.clear("follow-released");
        }
        crate::core::listen::observe(self, previous, next, at);
        crate::core::network::observe(self, previous, next, at);
        permission_observe(self, next, at);
        login_approval_observe(self, next, at);
        phone_handoff_observe(self, previous, next, at);
    }
}

/// A phone took Bluetooth headphones from this Mac or asked for them back
/// (`suite_desktop_core::handoff`): one line when the request is over. A
/// line is not repeated, not even when a late device call corrects the
/// outcome. The view shows every record the node keeps, so a request that
/// ends between two polls is in the next snapshot whatever else ended
/// meanwhile.
fn phone_handoff_observe(feed: &mut ActivityFeed, previous: Option<&Snapshot>, next: &Snapshot, at: f64) {
    let Some(previous) = previous else { return };
    for line in &next.peers.phone_activity {
        let seen = previous.peers.phone_activity.iter().any(|p| p.id == line.id && p.state != "running");
        if line.state == "running" || seen {
            continue;
        }
        let status = if line.state == "ok" { Status::Ok } else { Status::Problem };
        feed.push(draft(status, Area::Devices, line.text.clone(), line.detail.clone()), at);
    }
}

/// The login item waits for the user's approval: one line while it lasts.
fn login_approval_observe(feed: &mut ActivityFeed, next: &Snapshot, at: f64) {
    use crate::core::settings_area::{PreferenceAction, LOGIN_APPROVAL_DETAIL, LOGIN_APPROVAL_TITLE, OPEN_LOGIN_ITEMS};
    if !next.ui.login_needs_approval {
        feed.clear("login-approval");
    } else if !feed.has_key("login-approval") {
        feed.push(
            draft(Status::Attention, Area::Settings, LOGIN_APPROVAL_TITLE, LOGIN_APPROVAL_DETAIL)
                .key("login-approval")
                .primary(OPEN_LOGIN_ITEMS, Command::Preference(PreferenceAction::OpenLoginItems)),
            at,
        );
    }
}

/// A privacy permission in the way: one line while it lasts.
fn permission_observe(feed: &mut ActivityFeed, next: &Snapshot, at: f64) {
    match crate::core::permission::permission_vm(next) {
        Some(p) => {
            let shown = feed.events.iter().any(|e| e.key == Some("permission") && e.title == p.title);
            if !shown {
                feed.push(
                    draft(p.status, Area::Send, p.title, p.detail)
                        .key("permission")
                        .primary(crate::core::permission::OPEN_SETTINGS, p.command),
                    at,
                );
            }
        }
        None => feed.clear("permission"),
    }
}

/// Automatic mode is paused by a phone.
fn released(snapshot: &Snapshot) -> bool {
    snapshot.ui.sender.follow.as_ref().is_some_and(|f| f.released)
}

fn diff(previous: Option<&Snapshot>, next: &Snapshot) -> Vec<Draft> {
    let mut out = Vec::new();
    let sender = &next.ui.sender;

    // Lasting conditions: reported on the first poll too.
    let was_problem = previous.and_then(Snapshot::send_problem);
    if let Some(problem) = next.send_problem() {
        if was_problem.as_deref() != Some(problem.as_str()) {
            out.push(
                draft(Status::Problem, Area::Send, problem, "Audio Suite keeps the stream ready and resumes when the phone answers.")
                    .key("send-problem")
                    .primary("Show stream", Command::Navigate(Area::Send))
                    .secondary("Stop sending", Command::StopSending),
            );
        }
    } else if was_problem.is_some() && sender.running {
        out.push(draft(Status::Ok, Area::Send, "The phone answers again", "The stream continues."));
    }

    let previous_save = previous.and_then(|p| p.ui.save_error.clone());
    if let Some(error) = &next.ui.save_error {
        if previous_save.as_ref() != Some(error) {
            out.push(
                draft(Status::Problem, Area::Settings, "Could not save the settings", error.clone())
                    .key("save-error")
                    .primary("Show settings", Command::Navigate(Area::Settings)),
            );
        }
    }

    let note_before = previous.and_then(|p| p.ui.sender.follow_note.clone());
    if let Some(note) = &next.ui.sender.follow_note {
        if note_before.as_ref() != Some(note) {
            out.push(
                draft(Status::Attention, Area::Send, "Automatic streaming is not running", note.clone())
                    .key("follow-note")
                    .primary("Show stream", Command::Navigate(Area::Send)),
            );
        }
    }
    if released(next) && !previous.is_some_and(released) {
        let title = match next.ui.sender.follow.as_ref().and_then(|f| f.used_by.clone()) {
            Some(mac) => format!("Paused: iPhone used by {mac}"),
            None => "Paused by the phone".to_owned(),
        };
        out.push(
            draft(Status::Attention, Area::Send, title, "Resume streaming to iPhone to play there again.")
                .key("follow-released")
                .primary("Resume", Command::ResumeStreaming),
        );
    }

    let driver_changed = previous.is_none_or(|p| p.driver.state != next.driver.state);
    if driver_changed {
        match next.driver.state {
            DriverState::Missing => out.push(
                draft(
                    Status::Problem,
                    Area::Settings,
                    "Audio driver not installed",
                    "Needed for the \"iPhone (Mac Audio Bridge)\" output. Installing asks for an administrator password.",
                )
                .key("driver")
                .primary("Install", Command::InstallDriver)
                .secondary("Show settings", Command::Navigate(Area::Settings)),
            ),
            DriverState::Outdated => out.push(
                draft(
                    Status::Attention,
                    Area::Settings,
                    match &next.driver.bundled {
                        Some(v) => format!("Audio driver update to {v}"),
                        None => "Audio driver update".to_owned(),
                    },
                    "Asks for an administrator password; sound stops for a few seconds.",
                )
                .key("driver")
                .primary("Update", Command::InstallDriver),
            ),
            DriverState::Current if previous.is_some() => out.push(
                draft(Status::Ok, Area::Settings, "Audio driver is up to date", next.driver.installed.clone().unwrap_or_default())
                    .key("driver"),
            ),
            _ => {}
        }
    }

    // Updates: a newer version waits, or an install stopped. A check that
    // got no answer stays on the Settings line (offline is no alert).
    let update_changed = previous.is_none_or(|p| p.update.state != next.update.state);
    if update_changed {
        match &next.update.state {
            UpdateState::Available(release) => out.push(
                draft(
                    Status::Attention,
                    Area::Settings,
                    format!("Audio Suite {} is available", release.version),
                    "Downloads, checks and installs it, then restarts Audio Suite.",
                )
                .key("update")
                .primary("Update", Command::Preference(PreferenceAction::InstallUpdate)),
            ),
            UpdateState::Failed(error) => out.push(
                draft(Status::Problem, Area::Settings, "The update did not install", error.clone())
                    .key("update")
                    .primary("Check again", Command::Preference(PreferenceAction::CheckForUpdates)),
            ),
            _ => {}
        }
    }

    let tailscale_before = previous.map(|p| p.ui.internet.tailscale.as_str());
    let tailscale = next.ui.internet.tailscale.as_str();
    if tailscale_before != Some(tailscale) {
        match tailscale {
            "notRunning" | "notInstalled" => out.push(
                draft(Status::Attention, Area::Network, "Tailscale is not running", next.ui.internet.tailscale_label.clone())
                    .key("tailscale")
                    .primary("Show network", Command::Navigate(Area::Network)),
            ),
            "on" if previous.is_some() => out.push(
                draft(Status::Ok, Area::Network, "Tailscale is on", next.ui.internet.tailscale_label.clone()).key("tailscale"),
            ),
            _ => {}
        }
    }

    // Transitions. Without a previous snapshot (the first poll, or a command
    // that answers before it) the baseline is "nothing runs": a stream that
    // is already going (automatic streaming at launch) is a start too.
    let baseline;
    let previous = match previous {
        Some(previous) => previous,
        None => {
            baseline = Snapshot::empty();
            &baseline
        }
    };
    let before = &previous.ui.sender;
    // In automatic mode the sender runs all the time: "sending" starts and
    // stops with the output (as the tray counts it).
    let stop = next.stop_command();
    let stop_label = if stop == Command::StopSending { "Stop sending" } else { "Switch back" };
    if next.sending() && !previous.sending() {
        out.push(
            draft(Status::Progress, Area::Send, "Sending started", format!("{} · waiting for a phone", sender.device))
                .key("sender")
                .primary("Show stream", Command::Navigate(Area::Send))
                .secondary(stop_label, stop.clone()),
        );
    } else if !next.sending() && previous.sending() && !released(next) {
        // (A phone's pause has a line of its own, below.)
        out.push(draft(Status::Off, Area::Send, "Sending stopped", before.device.clone()).key("sender"));
    }
    if sender.running && sender.streaming_to != before.streaming_to {
        match &sender.streaming_to {
            Some(to) => out.push(
                draft(Status::Ok, Area::Send, format!("Streaming to {to}"), sender.device.clone())
                    .key("sender")
                    .primary("Show stream", Command::Navigate(Area::Send))
                    .secondary(stop_label, stop.clone()),
            ),
            None => out.push(
                draft(Status::Progress, Area::Send, "Waiting for a phone", "The phone disconnected or was switched off.")
                    .key("sender"),
            ),
        }
    }
    let receiver = &next.ui.receiver;
    let receiver_before = &previous.ui.receiver;
    if receiver.running != receiver_before.running {
        let mac = receiver.mac.clone().or_else(|| receiver_before.mac.clone()).unwrap_or_else(|| "a Mac".into());
        out.push(if receiver.running && receiver.receiving {
            // Already playing at the first poll: no "connecting" line to
            // stay open for good.
            draft(Status::Ok, Area::Receive, format!("Playing {mac} here"), "Listen").key("receiver")
        } else if receiver.running {
            draft(Status::Progress, Area::Receive, format!("Connecting to {mac}"), "Listen").key("receiver")
        } else {
            draft(Status::Off, Area::Receive, format!("Stopped playing {mac}"), "Listen").key("receiver")
        });
    } else if receiver.running && receiver.receiving && !receiver_before.receiving {
        let mac = receiver.mac.clone().unwrap_or_else(|| "a Mac".into());
        out.push(draft(Status::Ok, Area::Receive, format!("Playing {mac} here"), "Listen").key("receiver"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;
    use suite_desktop_core::handoff::PhoneActivityView;

    #[test]
    fn a_waiting_update_is_one_line_with_its_key_and_offline_is_none() {
        use crate::core::settings_area::tests::with_update;
        let before = rich_snapshot();
        let mut feed = ActivityFeed::new();
        feed.observe(None, &before, 0.0);
        let mut offline = before.clone();
        offline.update.supported = true;
        offline.update.state = UpdateState::CheckFailed("offline".into());
        feed.observe(Some(&before), &offline, 1.0);
        assert!(!feed.has_key("update"), "a check without an answer is no alert");
        let waiting = with_update(before.clone());
        feed.observe(Some(&offline), &waiting, 2.0);
        let line = feed.events().iter().find(|e| e.key == Some("update")).expect("the update line");
        assert_eq!(line.title, "Audio Suite 0.4.0 is available");
        assert_eq!(line.primary, Some(("Update".into(), Command::Preference(PreferenceAction::InstallUpdate))));
        let mut failed = waiting.clone();
        failed.update.state = UpdateState::Failed("the download's checksum does not match".into());
        feed.observe(Some(&waiting), &failed, 3.0);
        let lines: Vec<_> = feed.events().iter().filter(|e| e.key == Some("update")).collect();
        assert_eq!(lines.len(), 1, "the same line, now the failure");
        assert_eq!(lines[0].status, Status::Problem);
    }

    #[test]
    fn counts_are_pluralised() {
        assert_eq!(lines_label(0), "0 lines");
        assert_eq!(lines_label(1), "1 line");
        assert_eq!(lines_label(2), "2 lines");
        assert_eq!(needs_look_label(0), "0 need a look");
        assert_eq!(needs_look_label(1), "1 needs a look");
        assert_eq!(needs_look_label(3), "3 need a look");
    }

    #[test]
    fn an_empty_feed_summarises_without_plurals_gone_wrong() {
        assert_eq!(ActivityFeed::new().summary(), "0 lines · 0 need a look");
    }

    fn idle() -> Snapshot {
        let mut s = rich_snapshot();
        s.ui.sender.running = false;
        s.ui.sender.streaming_to = None;
        s.driver.state = DriverState::Current;
        s
    }

    #[test]
    fn a_phone_taking_or_returning_headphones_gets_one_line_when_it_is_over() {
        let line = |id: &str, state: &'static str, text: &str| PhoneActivityView {
            id: id.into(),
            text: text.into(),
            detail: "Started from Test Phone.".into(),
            state,
        };
        let mut feed = ActivityFeed::new();
        let mut before = idle();
        // Over before the window opened: not news.
        before.peers.phone_activity.push(line("zz", "ok", "Old Headphones moved to Test Phone"));
        feed.observe(None, &before, 0.0);
        assert!(feed.events().is_empty());

        // While the phone takes them: nothing yet.
        let mut during = before.clone();
        during.peers.phone_activity.push(line("aa", "running", "Test Headphones to Test Phone: moving"));
        feed.observe(Some(&before), &during, 1.0);
        assert!(feed.events().is_empty());

        // Over: one line.
        let mut after = during.clone();
        after.peers.phone_activity[1] = line("aa", "ok", "Test Headphones moved to Test Phone");
        feed.observe(Some(&during), &after, 2.0);
        assert_eq!(feed.events().len(), 1);
        assert_eq!(
            (feed.events()[0].status, feed.events()[0].title.as_str(), feed.events()[0].detail.as_str()),
            (Status::Ok, "Test Headphones moved to Test Phone", "Started from Test Phone.")
        );
        assert_eq!(feed.events()[0].area, Area::Devices);

        // Polling again, or a corrected outcome, adds nothing.
        let ok = after;
        feed.observe(Some(&ok), &ok, 3.0);
        let mut after = ok.clone();
        after.peers.phone_activity[1] = line("aa", "failed", "Test Phone could not take Test Headphones");
        feed.observe(Some(&ok), &after, 4.0);
        assert_eq!(feed.events().len(), 1);

        // Back on this Mac, and one that did not work.
        let mut later = after.clone();
        later.peers.phone_activity.insert(0, line("bb", "ok", "Test Headphones: back on this Mac"));
        later.peers.phone_activity.insert(0, line("cc", "failed", "Test Headphones did not come back"));
        feed.observe(Some(&after), &later, 5.0);
        let mut statuses: Vec<Status> = feed.events().iter().map(|e| e.status).collect();
        statuses.sort();
        // `Status` orders Problem first, as the feed does.
        assert_eq!(statuses, [Status::Problem, Status::Ok, Status::Ok]);
        assert!(feed.events().iter().any(|e| e.status == Status::Problem && e.title == "Test Headphones did not come back"));
        assert!(feed.events().iter().any(|e| e.title == "Test Headphones: back on this Mac" && e.status == Status::Ok));
        let phone_lines: Vec<&ActivityEvent> = feed.events().iter().filter(|e| e.area == Area::Devices).collect();
        assert_eq!(phone_lines.len(), 3);
        assert!(phone_lines.iter().all(|e| e.key.is_none() && !e.done), "phone lines are one-off and start open");
    }

    #[test]
    fn requests_ending_between_two_polls_all_get_their_line() {
        // Six requests end while the window is not polled. The node keeps
        // twenty records and the view shows them all, so each one is in
        // the next snapshot and gets its line, the oldest too.
        let line = |n: usize, state: &'static str| PhoneActivityView {
            id: format!("{n:02x}").repeat(16),
            text: format!("Test Headphones {n} moved to Test Phone"),
            detail: "Started from Test Phone.".into(),
            state,
        };
        let mut feed = ActivityFeed::new();
        let mut before = idle();
        for n in 0..6 {
            before.peers.phone_activity.push(line(n, "running"));
        }
        feed.observe(None, &before, 0.0);
        assert!(feed.events().is_empty());
        let mut after = before.clone();
        for line in after.peers.phone_activity.iter_mut() {
            line.state = "ok";
        }
        feed.observe(Some(&before), &after, 1.0);
        let titles: Vec<&str> = feed.events().iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles.len(), 6, "{titles:?}");
        assert!(titles.iter().any(|t| t.starts_with("Test Headphones 0 ")), "the oldest one too: {titles:?}");
        // Again, and with one of them corrected: nothing more.
        after.peers.phone_activity[0].state = "failed";
        feed.observe(Some(&after), &after, 2.0);
        assert_eq!(feed.events().len(), 6);
    }

    #[test]
    fn first_poll_reports_lasting_conditions_only() {
        let mut feed = ActivityFeed::new();
        let mut s = idle();
        s.driver.state = DriverState::Missing;
        feed.observe(None, &s, 0.0);
        assert_eq!(feed.events().len(), 1);
        assert_eq!(feed.events()[0].title, "Audio driver not installed");
        assert_eq!(feed.events()[0].status, Status::Problem);
        assert_eq!(feed.events()[0].primary, Some(("Install".into(), Command::InstallDriver)));
    }

    #[test]
    fn a_stream_already_running_at_the_first_poll_is_a_start() {
        // Manual mode, streaming to a phone at the first poll.
        let mut feed = ActivityFeed::new();
        let mut s = rich_snapshot();
        s.driver.state = DriverState::Current;
        feed.observe(None, &s, 0.0);
        let sender: Vec<_> = feed.events().iter().filter(|e| e.key == Some("sender")).collect();
        assert_eq!(sender.len(), 1);
        assert_eq!(sender[0].title, "Streaming to Test Phone");
        assert!(feed.open_count(Status::Ok) >= 1, "the summary counts it");

        // Automatic streaming active at launch, waiting for a phone.
        let mut feed = ActivityFeed::new();
        let mut s = crate::core::view_model::tests::automatic_snapshot(true, false);
        s.driver.state = DriverState::Current;
        feed.observe(None, &s, 0.0);
        let sender: Vec<_> = feed.events().iter().filter(|e| e.key == Some("sender")).collect();
        assert_eq!(sender.len(), 1, "one line, not none: {:?}", feed.events());
        assert_eq!(sender[0].title, "Sending started");
        assert_eq!(sender[0].status, Status::Progress);
        assert_eq!(sender[0].secondary.as_ref().map(|(_, c)| c.clone()), Some(Command::SwitchBackOutput));
        assert_eq!(feed.open_count(Status::Progress), 1);
    }

    #[test]
    fn a_listener_already_running_at_the_first_poll_is_a_start() {
        let mut feed = ActivityFeed::new();
        let mut s = idle();
        s.driver.state = DriverState::Current;
        s.ui.receiver.running = true;
        s.ui.receiver.mac = Some("Test Mac (2)".into());
        feed.observe(None, &s, 0.0);
        assert!(feed.events().iter().any(|e| e.title == "Connecting to Test Mac (2)"));

        // Already playing: one closed-out line, never an open "Connecting".
        let mut feed = ActivityFeed::new();
        s.ui.receiver.receiving = true;
        feed.observe(None, &s, 0.0);
        let lines: Vec<_> = feed.events().iter().filter(|e| e.key == Some("receiver")).collect();
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].title.as_str(), lines[0].status), ("Playing Test Mac (2) here", Status::Ok));
        assert_eq!(feed.open_count(Status::Progress), 0);
    }

    #[test]
    fn automatic_start_later_and_stop_are_lines_too() {
        let mut feed = ActivityFeed::new();
        let mut quiet = crate::core::view_model::tests::automatic_snapshot(false, false);
        quiet.driver.state = DriverState::Current;
        quiet.ui.sender.streaming_to = None;
        feed.observe(None, &quiet, 0.0);
        assert!(feed.events().iter().all(|e| e.key != Some("sender")), "output is not ours: nothing sends");

        let mut sending = crate::core::view_model::tests::automatic_snapshot(true, false);
        sending.driver.state = DriverState::Current;
        feed.observe(Some(&quiet), &sending, 1.0);
        assert_eq!(feed.events()[0].title, "Sending started");

        feed.observe(Some(&sending), &quiet, 2.0);
        assert_eq!(feed.events()[0].title, "Sending stopped");
        assert_eq!(feed.events().iter().filter(|e| e.key == Some("sender")).count(), 1);
    }

    #[test]
    fn the_empty_hint_never_invites_to_start_while_sending() {
        assert_eq!(empty_hint(false, "⌘↩"), "Nothing happened yet. Start sending with ⌘↩.");
        assert!(!empty_hint(true, "⌘↩").contains("Start sending"));
    }

    #[test]
    fn a_login_item_waiting_for_approval_is_one_line_while_it_waits() {
        use crate::core::settings_area::{PreferenceAction, LOGIN_APPROVAL_TITLE};
        let mut feed = ActivityFeed::new();
        let a = idle();
        let mut b = a.clone();
        b.ui.login_needs_approval = true;
        feed.observe(Some(&a), &b, 1.0);
        feed.observe(Some(&b), &b, 2.0);
        let lines: Vec<_> = feed.events().iter().filter(|e| e.title == LOGIN_APPROVAL_TITLE).collect();
        assert_eq!(lines.len(), 1, "polled again: no duplicate");
        assert_eq!(lines[0].status, Status::Attention);
        assert_eq!(lines[0].primary.as_ref().map(|p| &p.1), Some(&Command::Preference(PreferenceAction::OpenLoginItems)));
        feed.observe(Some(&b), &a, 3.0);
        assert!(feed.events().iter().all(|e| e.title != LOGIN_APPROVAL_TITLE), "allowed: gone");
    }

    #[test]
    fn start_stream_and_stop_make_one_sender_line() {
        let mut feed = ActivityFeed::new();
        let a = idle();
        let mut b = a.clone();
        b.ui.sender.running = true;
        feed.observe(Some(&a), &b, 1.0);
        assert_eq!(feed.events()[0].title, "Sending started");
        let mut c = b.clone();
        c.ui.sender.streaming_to = Some("Test Phone".into());
        feed.observe(Some(&b), &c, 2.0);
        // Same key: the line is replaced, not stacked.
        assert_eq!(feed.events().len(), 1);
        assert_eq!(feed.events()[0].title, "Streaming to Test Phone");
        assert_eq!(feed.events()[0].status, Status::Ok);
        feed.observe(Some(&c), &a, 3.0);
        assert_eq!(feed.events().len(), 1);
        assert_eq!(feed.events()[0].title, "Sending stopped");
        assert_eq!(feed.events()[0].status, Status::Off);
    }

    #[test]
    fn a_phone_that_stops_answering_is_a_problem_until_it_answers() {
        let mut feed = ActivityFeed::new();
        let a = rich_snapshot();
        let mut b = a.clone();
        b.ui.sender.link = Some("noResponse".into());
        feed.observe(Some(&a), &b, 1.0);
        assert_eq!(feed.needs_look(), 1);
        let problem = &feed.events()[0];
        assert_eq!(problem.status, Status::Problem);
        assert_eq!(problem.secondary, Some(("Stop sending".into(), Command::StopSending)));
        // Polled again unchanged: no duplicate.
        feed.observe(Some(&b), &b, 2.0);
        assert_eq!(feed.needs_look(), 1);
        feed.observe(Some(&b), &a, 3.0);
        assert_eq!(feed.needs_look(), 0, "the problem clears when it ends");
        assert_eq!(feed.events()[0].title, "The phone answers again");
    }

    #[test]
    fn groups_follow_the_status_order_and_order_walks_them() {
        let mut feed = ActivityFeed::new();
        let a = idle();
        let mut b = a.clone();
        b.ui.sender.running = true;
        b.ui.internet.tailscale = "notRunning".into();
        b.driver.state = DriverState::Missing;
        feed.observe(Some(&a), &b, 1.0);
        let groups: Vec<_> = feed.grouped().into_iter().map(|(s, _)| s).collect();
        assert_eq!(groups, vec![Status::Problem, Status::Attention, Status::Progress]);
        let order = feed.order();
        assert_eq!(order.len(), 3);
        assert_eq!(feed.get(order[0]).unwrap().status, Status::Problem);
    }

    #[test]
    fn a_phone_that_takes_over_pauses_automatic_mode() {
        use crate::core::view_model::tests::automatic_snapshot;
        let mut feed = ActivityFeed::new();
        let streaming = automatic_snapshot(true, false);
        let paused = automatic_snapshot(true, true);
        feed.observe(Some(&streaming), &paused, 1.0);
        assert_eq!(feed.events()[0].title, "Paused: iPhone used by Test Mac (2)");
        assert_eq!(feed.events()[0].primary, Some(("Resume".into(), Command::ResumeStreaming)));
        feed.observe(Some(&paused), &paused, 2.0);
        assert_eq!(feed.needs_look(), 1, "no duplicate while it lasts");
        feed.observe(Some(&paused), &streaming, 3.0);
        assert_eq!(feed.needs_look(), 0, "cleared when streaming resumes");
    }

    #[test]
    fn automatic_mode_sends_with_the_output_not_the_sender() {
        use crate::core::view_model::tests::automatic_snapshot;
        let mut feed = ActivityFeed::new();
        let mut idle = automatic_snapshot(false, false);
        idle.ui.sender.running = false;
        idle.ui.sender.follow = None;
        idle.ui.settings.follow_output = false;
        let waiting = automatic_snapshot(false, false);
        feed.observe(Some(&idle), &waiting, 1.0);
        assert!(feed.events().iter().all(|e| e.title != "Sending started"), "turning automatic mode on sends nothing");
        let ours = automatic_snapshot(true, false);
        feed.observe(Some(&waiting), &ours, 2.0);
        let started = feed.events().iter().find(|e| e.title == "Sending started").unwrap();
        assert_eq!(started.secondary, Some(("Switch back".into(), Command::SwitchBackOutput)));
        feed.observe(Some(&ours), &waiting, 3.0);
        assert_eq!(feed.events()[0].title, "Sending stopped");
    }

    #[test]
    fn mark_done_and_counts() {
        let mut feed = ActivityFeed::new();
        feed.record_error(&Command::StartSending, "Port 49000 is in use.", 0.0);
        feed.record_error(&Command::InstallDriver, "Cancelled.", 0.0);
        assert_eq!(feed.needs_look(), 2);
        assert_eq!(feed.needs_look_in(Area::Settings), (1, Some(Status::Problem)));
        let id = feed.events()[0].id;
        assert!(feed.toggle_done(id));
        assert_eq!(feed.needs_look(), 1);
        assert!(feed.toggle_done(id));
        feed.mark_all_done();
        assert_eq!(feed.needs_look(), 0);
        assert!(!feed.toggle_done(9999));
        assert_eq!(feed.events()[1].title, "Start sending did not work");
        assert_eq!(feed.events()[1].primary, Some(("Try again".into(), Command::StartSending)));
    }

    #[test]
    fn the_same_failure_again_is_one_line_with_a_count() {
        let mut feed = ActivityFeed::new();
        feed.record_error(&Command::StartSending, "Port 49000 is in use.", 0.0);
        feed.record_error(&Command::InstallDriver, "Cancelled.", 1.0);
        let first = feed.events()[1].id;
        feed.toggle_done(first);
        feed.record_error(&Command::StartSending, "Port 49001 is in use.", 2.0);
        feed.record_error(&Command::StartSending, "Port 49002 is in use.", 3.0);
        assert_eq!(feed.events().len(), 2, "repeats do not pile up");
        let repeat = &feed.events()[0];
        assert_eq!(repeat.id, first, "a repeat keeps its line's id (a selection on it stays)");
        assert_eq!(repeat.count, 3);
        assert_eq!(repeat.label(), "Start sending did not work · 3×");
        assert_eq!(repeat.detail, "Port 49002 is in use.", "the latest reason");
        assert_eq!(repeat.at, 3.0);
        assert!(!repeat.done, "a repeat opens the line again");
        assert_eq!(feed.events()[1].label(), "Install the audio driver did not work");
    }

    #[test]
    fn clear_done_removes_only_what_is_marked_done() {
        let mut feed = ActivityFeed::new();
        feed.record_error(&Command::StartSending, "Port 49000 is in use.", 0.0);
        feed.record_error(&Command::InstallDriver, "Cancelled.", 1.0);
        assert_eq!(feed.done_count(), 0);
        let driver = feed.events()[0].id;
        feed.toggle_done(driver);
        assert_eq!(feed.done_count(), 1);
        feed.clear_done();
        assert_eq!(feed.events().len(), 1);
        assert_eq!(feed.events()[0].title, "Start sending did not work");
        assert_eq!(feed.done_count(), 0);
    }

    #[test]
    fn the_feed_is_capped() {
        let mut feed = ActivityFeed::new();
        for i in 0..(CAPACITY + 20) {
            feed.push(draft(Status::Problem, Area::Send, format!("Event {i}"), "x"), i as f64);
        }
        assert_eq!(feed.events().len(), CAPACITY);
        assert_eq!(feed.events()[0].at, (CAPACITY + 19) as f64, "newest first");
    }
}
