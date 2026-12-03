//! Now Playing: what plays on this Mac as the phone sees it (the track
//! line), with the artwork fetched separately by its key (kept out of the
//! once-a-second state).

use crate::core::command::Area;
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub struct NowPlayingVm {
    pub title: String,
    /// "Artist · App · playing".
    pub line: String,
    pub playing: bool,
    /// The artwork to show (`None`: no picture).
    pub artwork_key: Option<String>,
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
    Some(NowPlayingVm { title, line: parts.join(" · "), playing: playing.playing, artwork_key: playing.artwork_key.clone() })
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
        actions: Vec::new(),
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
}
