//! Now Playing: what plays on this Mac as the phone sees it (the track
//! line), with the artwork fetched separately by its key (kept out of the
//! once-a-second state), and Previous, Play / Pause and Next for this
//! Mac's player (the commands the phone sends, run from this Mac).

use bridge_proto::media::MediaCommand;

use crate::core::command::{entry, Area, Command, PaletteEntry};
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::Snapshot;

/// One of the card's player buttons.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaButtonVm {
    /// The element id ("now-playing-previous").
    pub id: &'static str,
    /// The short text on the button.
    pub label: &'static str,
    /// What a screen reader announces ("Previous track").
    pub accessible_label: &'static str,
    pub command: Command,
    /// Drawn as the main button (Play / Pause).
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NowPlayingVm {
    pub title: String,
    /// "Artist · App · playing".
    pub line: String,
    pub playing: bool,
    /// The artwork to show (`None`: no picture).
    pub artwork_key: Option<String>,
    /// Previous, Play or Pause (the opposite of the state), Next; empty
    /// when this Mac's player cannot be controlled now.
    pub controls: Vec<MediaButtonVm>,
}

impl NowPlayingVm {
    /// The accessible name of the card.
    pub fn label(&self) -> String {
        format!("Now playing: {}. {}", self.title, self.line)
    }
}

pub fn now_playing_vm(snapshot: &Snapshot) -> Option<NowPlayingVm> {
    let playing = snapshot.ui.media.now_playing.as_ref()?;
    let title = if playing.title.trim().is_empty() { "Untitled".to_owned() } else { playing.title.clone() };
    let mut parts: Vec<String> = [&playing.artist, &playing.app].into_iter().flatten().filter(|s| !s.is_empty()).cloned().collect();
    parts.push(if playing.playing { "playing" } else { "paused" }.to_owned());
    // The player takes commands only while the sender's media system says
    // so (the same condition the phone's commands need).
    let controls = if snapshot.ui.media.forwarding == Some(true) { media_buttons(playing.playing) } else { Vec::new() };
    Some(NowPlayingVm {
        title,
        line: parts.join(" · "),
        playing: playing.playing,
        artwork_key: playing.artwork_key.clone(),
        controls,
    })
}

/// The player buttons in display order. Play / Pause sends the explicit
/// command the label names, so a second click on a state that has not
/// refreshed yet does not undo the first.
fn media_buttons(playing: bool) -> Vec<MediaButtonVm> {
    let (label, command) = if playing { ("Pause", MediaCommand::Pause) } else { ("Play", MediaCommand::Play) };
    vec![
        MediaButtonVm {
            id: "now-playing-previous",
            label: "Previous",
            accessible_label: "Previous track",
            command: Command::Media(MediaCommand::PreviousTrack),
            primary: false,
        },
        MediaButtonVm {
            id: "now-playing-play-pause",
            label,
            accessible_label: label,
            command: Command::Media(command),
            primary: true,
        },
        MediaButtonVm {
            id: "now-playing-next",
            label: "Next",
            accessible_label: "Next track",
            command: Command::Media(MediaCommand::NextTrack),
            primary: false,
        },
    ]
}

/// The palette's player entries, while the card shows its buttons.
pub fn palette_entries(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let Some(vm) = now_playing_vm(snapshot) else { return };
    for button in vm.controls {
        out.push(
            entry(button.command, "Stream", button.accessible_label)
                .keywords(&["media", "now playing", "player", "track", "music"]),
        );
    }
}

/// The list fallback's "Now playing" section (empty when nothing plays).
pub fn fallback(snapshot: &Snapshot) -> Option<FallbackSection> {
    let vm = now_playing_vm(snapshot)?;
    let row = FallbackRow {
        id: "now-playing".into(),
        area: Area::Send,
        status: if vm.playing { Status::Ok } else { Status::Off },
        title: vm.title,
        detail: vm.line,
        // Play / Pause first: the first action is the primary one.
        actions: {
            let mut buttons = vm.controls;
            if !buttons.is_empty() {
                buttons.swap(0, 1);
            }
            buttons.into_iter().map(|b| (b.accessible_label.to_owned(), b.command)).collect()
        },
    };
    Some(FallbackSection { id: "now-playing", title: "Now playing", rows: vec![row] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn the_track_line_names_artist_app_and_state() {
        let vm = now_playing_vm(&rich_snapshot()).unwrap();
        assert_eq!(vm.title, "Test Track");
        assert_eq!(vm.line, "Test Artist · Player · playing");
        assert_eq!(vm.artwork_key.as_deref(), Some("art-1"));
        assert_eq!(vm.label(), "Now playing: Test Track. Test Artist · Player · playing");
    }

    #[test]
    fn untitled_and_paused_and_nothing() {
        let mut s = rich_snapshot();
        let np = s.ui.media.now_playing.as_mut().unwrap();
        np.title = " ".into();
        np.artist = None;
        np.playing = false;
        let vm = now_playing_vm(&s).unwrap();
        assert_eq!((vm.title.as_str(), vm.line.as_str()), ("Untitled", "Player · paused"));
        s.ui.media.now_playing = None;
        assert!(now_playing_vm(&s).is_none());
        assert!(fallback(&s).is_none());
    }

    fn labels_and_commands(vm: &NowPlayingVm) -> Vec<(&'static str, Command)> {
        vm.controls.iter().map(|b| (b.accessible_label, b.command.clone())).collect()
    }

    #[test]
    fn the_buttons_follow_the_play_state_and_send_the_players_commands() {
        let mut s = rich_snapshot();
        let vm = now_playing_vm(&s).unwrap();
        assert_eq!(
            labels_and_commands(&vm),
            [
                ("Previous track", Command::Media(MediaCommand::PreviousTrack)),
                ("Pause", Command::Media(MediaCommand::Pause)),
                ("Next track", Command::Media(MediaCommand::NextTrack)),
            ]
        );
        assert_eq!(vm.controls.iter().map(|b| b.label).collect::<Vec<_>>(), ["Previous", "Pause", "Next"]);
        s.ui.media.now_playing.as_mut().unwrap().playing = false;
        let vm = now_playing_vm(&s).unwrap();
        assert_eq!(vm.controls[1].accessible_label, "Play");
        assert_eq!(vm.controls[1].command, Command::Media(MediaCommand::Play));
        // The list fallback has them too, Play first (its primary).
        let row = &fallback(&s).unwrap().rows[0];
        assert_eq!(row.actions[0], ("Play".to_owned(), Command::Media(MediaCommand::Play)));
        assert_eq!(row.actions.len(), 3);
    }

    #[test]
    fn no_buttons_when_the_player_cannot_be_controlled() {
        let mut s = rich_snapshot();
        for forwarding in [Some(false), None] {
            s.ui.media.forwarding = forwarding;
            let vm = now_playing_vm(&s).unwrap();
            assert!(vm.controls.is_empty(), "{forwarding:?}");
            assert!(fallback(&s).unwrap().rows[0].actions.is_empty());
            let mut entries = Vec::new();
            palette_entries(&s, &mut entries);
            assert!(entries.is_empty());
        }
    }

    #[test]
    fn the_palette_offers_the_same_three_commands() {
        let mut entries = Vec::new();
        palette_entries(&rich_snapshot(), &mut entries);
        let labels: Vec<_> = entries.iter().map(|e| (e.label.as_str(), e.group)).collect();
        assert_eq!(labels, [("Previous track", "Stream"), ("Pause", "Stream"), ("Next track", "Stream")]);
        assert!(entries.iter().all(|e| e.matches("now playing")));
    }
}
