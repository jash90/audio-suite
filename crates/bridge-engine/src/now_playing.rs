//! Playback control of this computer from the phone (sender side), ported
//! from the Swift Mac sender's `MacMediaControl` and the `nowPlaying` /
//! `media` parts of `SenderController+Remote.swift`.
//!
//! - [`MediaSystem`]: the system integration (what plays, carrying out a
//!   command), behind a trait so tests never touch the system. macOS:
//!   `now_playing_macos` (mediaremote-adapter + MediaRemote). Other
//!   platforms have none yet (TODO: Windows GSMTC, Linux MPRIS).
//! - [`NowPlayingRelay`]: the pure state machine between the system and the
//!   phones: builds [`NowPlayingInfo`], throttles it ([`NowPlayingThrottle`]),
//!   sends it to every phone on change and to a phone right after its hello,
//!   and passes a phone's `media` command on.
//! - [`MediaLink`]: what the sender's control thread holds: a started
//!   [`MediaSystem`] and the relay, fed the control messages after
//!   `SenderController::handle`.
//! - [`fit_artwork`], [`artwork_variants`]: the one place that sizes the
//!   artwork thumbnail: a large copy and a compact one per picture; each
//!   phone gets the one its capability allows
//!   ([`NowPlayingInfo::artwork_limit`] of its hello).

use std::sync::mpsc::{self, Receiver, Sender};

use bridge_proto::control::{ControlMessage, PhoneHello};
use bridge_proto::media::{AdapterSnapshot, MediaCommand, NowPlayingInfo, NowPlayingThrottle, ThrottleDecision};

use crate::sender_control::{SenderCommand, SessionId};

/// One observation of what plays on this computer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowPlayingSample {
    /// `None`: nothing plays (no player reports a title).
    pub snapshot: Option<AdapterSnapshot>,
    /// JPEG thumbnail within [`NowPlayingInfo::LARGE_ARTWORK_BYTES`] (see
    /// [`artwork_variants`]).
    pub artwork: Option<Vec<u8>>,
    /// The same picture within [`NowPlayingInfo::MAX_ARTWORK_BYTES`] (the
    /// same data when `artwork` already fits), for phones that do not take
    /// the large one.
    pub compact_artwork: Option<Vec<u8>>,
    /// The player's display name ("Music", "Spotify").
    pub app: Option<String>,
}

/// What a [`MediaSystem`] reports.
#[derive(Clone, Debug, PartialEq)]
pub enum NowPlayingEvent {
    Sample(Box<NowPlayingSample>),
    /// Now Playing cannot be read (adapter missing or failing).
    Unavailable(String),
}

/// The system side of media control. Implementations do their work on
/// their own threads: no method may block the control thread.
pub trait MediaSystem: Send {
    /// Starts watching what plays; observations go to `events`.
    fn start(&mut self, events: Sender<NowPlayingEvent>);
    /// Carries out a phone's command. `is_playing`: the current play state
    /// when known (a toggle-only method skips a play / pause that matches).
    fn perform(&mut self, command: MediaCommand, is_playing: Option<bool>);
    /// Whether commands can be carried out right now (`canControl`; false
    /// makes the phone fall back to muting).
    fn can_control(&self) -> bool;
    /// Stops watching (child processes, threads). Called once.
    fn stop(&mut self) {}
}

/// Swift `NowPlayingMonitor.artworkPixels`: the first thumbnail size tried.
pub const ARTWORK_PIXELS: u32 = 200;
/// The smallest thumbnail size tried before giving up.
pub const ARTWORK_MIN_PIXELS: u32 = 64;

/// Swift `NowPlayingMonitor.thumbnail`: `encode(max_pixels)` renders the
/// artwork as a JPEG whose longer side is at most `max_pixels`; the first
/// size from [`ARTWORK_PIXELS`] down (halving, at least
/// [`ARTWORK_MIN_PIXELS`]) that fits `max_bytes` wins. `None`: no size fits
/// or the image cannot be decoded.
///
/// The budgets come from [`artwork_variants`].
pub fn fit_artwork(max_bytes: usize, mut encode: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let mut pixels = ARTWORK_PIXELS;
    while pixels >= ARTWORK_MIN_PIXELS {
        let jpeg = encode(pixels)?;
        if jpeg.len() <= max_bytes {
            return Some(jpeg);
        }
        pixels /= 2;
    }
    None
}

/// The two copies of one picture (Swift `ArtworkThumbnail.Variants`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtworkVariants {
    /// Within [`NowPlayingInfo::LARGE_ARTWORK_BYTES`]: for a phone whose
    /// hello allows it ([`NowPlayingInfo::artwork_limit`]).
    pub large: Vec<u8>,
    /// Within [`NowPlayingInfo::MAX_ARTWORK_BYTES`]: for every other phone
    /// (`large` itself when it fits; `None`: no size fits).
    pub compact: Option<Vec<u8>>,
}

/// Swift `ArtworkThumbnail.variants`: the large copy by [`fit_artwork`]
/// within [`NowPlayingInfo::LARGE_ARTWORK_BYTES`], and the compact one
/// within [`NowPlayingInfo::MAX_ARTWORK_BYTES`] (encoded again only when the
/// large copy does not fit it). `None`: not even the large budget fits.
pub fn artwork_variants(mut encode: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<ArtworkVariants> {
    let large = fit_artwork(NowPlayingInfo::LARGE_ARTWORK_BYTES, &mut encode)?;
    let compact = if large.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES {
        Some(large.clone())
    } else {
        fit_artwork(NowPlayingInfo::MAX_ARTWORK_BYTES, &mut encode)
    };
    Some(ArtworkVariants { large, compact })
}

/// Swift `NowPlayingMonitor.artwork(for:)`: the thumbnails, recomputed only
/// when the adapter's artwork data changes.
#[derive(Debug, Default)]
pub struct ArtworkCache {
    source: Option<String>,
    thumbnail: Option<ArtworkVariants>,
}

impl ArtworkCache {
    pub fn get(
        &mut self,
        snapshot: Option<&AdapterSnapshot>,
        thumbnail: impl FnOnce(&[u8]) -> Option<ArtworkVariants>,
    ) -> Option<ArtworkVariants> {
        let source = snapshot.and_then(|s| s.artwork_base64.clone());
        if source != self.source {
            self.thumbnail = snapshot.and_then(AdapterSnapshot::artwork_data).and_then(|data| thumbnail(&data));
            self.source = source;
        }
        self.thumbnail.clone()
    }
}

/// Swift `MacMediaControl.makeInfo`. `wall_now`: Unix seconds (the
/// adapter's timestamps are wall-clock).
pub fn make_info(sample: &NowPlayingSample, can_control: bool, wall_now: f64) -> Option<NowPlayingInfo> {
    let snapshot = sample.snapshot.as_ref()?;
    Some(NowPlayingInfo {
        album: snapshot.album.clone(),
        app: sample.app.clone(),
        artist: snapshot.artist.clone(),
        artwork: sample.artwork.clone(),
        can_control,
        duration: snapshot.duration.filter(|d| *d > 0.0),
        elapsed: snapshot.elapsed(wall_now),
        is_playing: snapshot.is_playing,
        title: snapshot.title.clone().unwrap_or_default(),
    })
}

/// A session that said hello and its artwork budget
/// ([`NowPlayingInfo::artwork_limit`] of its hello, see [`phone_budget`]).
pub type PhoneBudget = (SessionId, usize);

/// The [`PhoneBudget`] of session `id` whose hello is `hello`.
pub fn phone_budget(id: SessionId, hello: &PhoneHello) -> PhoneBudget {
    (id, NowPlayingInfo::artwork_limit(Some(hello)))
}

/// The media part of the sender's control logic. Times: `uptime` is the
/// monotonic clock (throttle), `wall` Unix seconds (track position).
/// `phones` lists the sessions that said hello (the only ones that get
/// `nowPlaying`, Swift `broadcastNowPlaying`) with their artwork budgets:
/// the throttle holds the large artwork, each phone gets
/// [`NowPlayingInfo::outgoing`] for its budget.
#[derive(Debug, Default)]
pub struct NowPlayingRelay {
    throttle: NowPlayingThrottle,
    latest: Option<NowPlayingSample>,
    /// Why Now Playing cannot be read (`None`: it can).
    problem: Option<String>,
    can_control: bool,
    /// A deferred value is due at this uptime.
    flush_at: Option<f64>,
}

impl NowPlayingRelay {
    pub fn new() -> Self {
        Self::default()
    }

    /// A relay whose `canControl` starts at the system's (Swift seeds
    /// `method` in `init`), so the first pass does not take it for a change
    /// and send `null` before anything was observed.
    pub fn with_can_control(can_control: bool) -> Self {
        Self { can_control, ..Self::default() }
    }

    /// Why Now Playing cannot be read (`None`: it can, or nothing reported
    /// yet).
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// What plays, as last offered (`None`: nothing or not known).
    pub fn now_playing(&self, wall: f64) -> Option<NowPlayingInfo> {
        self.latest.as_ref().and_then(|s| make_info(s, self.can_control, wall))
    }

    /// Swift `MacMediaControl.handle(_:)`.
    pub fn event(
        &mut self,
        event: NowPlayingEvent,
        can_control: bool,
        uptime: f64,
        wall: f64,
        phones: &[PhoneBudget],
    ) -> Vec<SenderCommand> {
        match event {
            NowPlayingEvent::Sample(sample) => {
                self.latest = Some(*sample);
                self.problem = None;
            }
            NowPlayingEvent::Unavailable(reason) => {
                self.latest = None;
                self.problem = Some(reason);
            }
        }
        self.can_control = can_control;
        self.republish(uptime, wall, phones)
    }

    /// The ~50 Hz pass of the control thread: a deferred value whose time
    /// has come, and a republish when `can_control` changed (Swift
    /// `refreshMethod`).
    pub fn tick(&mut self, can_control: bool, uptime: f64, wall: f64, phones: &[PhoneBudget]) -> Vec<SenderCommand> {
        if can_control != self.can_control {
            self.can_control = can_control;
            return self.republish(uptime, wall, phones);
        }
        match self.flush_at {
            Some(at) if uptime >= at => {
                self.flush_at = None;
                match self.throttle.due(uptime) {
                    Some(value) => self.broadcast(&value, phones),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// A phone said hello: what it gets first (Swift `currentForNewPhone`;
    /// nothing before the first observation), sized for `budget`.
    pub fn hello(&self, (id, budget): PhoneBudget) -> Vec<SenderCommand> {
        match self.throttle.current() {
            Some(value) => vec![SenderCommand::Send(id, ControlMessage::NowPlaying(self.outgoing(&value, budget)))],
            None => Vec::new(),
        }
    }

    /// `value` as a phone with artwork budget `budget` receives it (Swift
    /// `MacMediaControl.outgoing`): the large artwork when it fits, else the
    /// compact copy of the same picture (none when `value` carries an older
    /// picture than the latest).
    fn outgoing(&self, value: &Option<NowPlayingInfo>, budget: usize) -> Option<NowPlayingInfo> {
        let info = value.as_ref()?;
        let compact = self
            .latest
            .as_ref()
            .filter(|latest| info.artwork.is_some() && info.artwork == latest.artwork)
            .and_then(|latest| latest.compact_artwork.as_deref());
        Some(info.outgoing(budget, compact))
    }

    fn broadcast(&self, value: &Option<NowPlayingInfo>, phones: &[PhoneBudget]) -> Vec<SenderCommand> {
        phones
            .iter()
            .map(|&(id, budget)| SenderCommand::Send(id, ControlMessage::NowPlaying(self.outgoing(value, budget))))
            .collect()
    }

    /// A phone's `media` command: what to carry out (Swift `perform`), with
    /// the current play state. Ignored before the session's hello.
    pub fn media(&self, command: MediaCommand, has_hello: bool) -> Option<(MediaCommand, Option<bool>)> {
        if !has_hello {
            return None;
        }
        let is_playing = self.latest.as_ref().and_then(|s| s.snapshot.as_ref()).map(|s| s.is_playing);
        Some((command, is_playing))
    }

    fn republish(&mut self, uptime: f64, wall: f64, phones: &[PhoneBudget]) -> Vec<SenderCommand> {
        let info = self.now_playing(wall);
        match self.throttle.offer(info, uptime) {
            ThrottleDecision::Send(value) => {
                self.flush_at = None;
                self.broadcast(&value, phones)
            }
            ThrottleDecision::Deferred { until } => {
                self.flush_at.get_or_insert(until);
                Vec::new()
            }
            ThrottleDecision::Unchanged => Vec::new(),
        }
    }
}

/// A started [`MediaSystem`] plus its [`NowPlayingRelay`], driven by the
/// sender's control thread. Stops the system on drop.
pub struct MediaLink {
    system: Box<dyn MediaSystem>,
    events: Receiver<NowPlayingEvent>,
    relay: NowPlayingRelay,
}

impl MediaLink {
    pub fn start(mut system: Box<dyn MediaSystem>) -> Self {
        let (tx, events) = mpsc::channel();
        system.start(tx);
        let relay = NowPlayingRelay::with_can_control(system.can_control());
        Self { system, events, relay }
    }

    pub fn relay(&self) -> &NowPlayingRelay {
        &self.relay
    }

    /// A message from session `id`, after `SenderController::handle` saw it
    /// (`has_hello`: the session has said hello by now). A hello gets the
    /// current Now Playing value (after the controller's status, as in
    /// Swift); a `media` command is carried out.
    pub fn message(&mut self, id: SessionId, message: &ControlMessage, has_hello: bool) -> Vec<SenderCommand> {
        match message {
            ControlMessage::Hello(hello) if has_hello => self.relay.hello(phone_budget(id, hello)),
            ControlMessage::Media(command) => {
                if let Some((command, is_playing)) = self.relay.media(*command, has_hello) {
                    self.system.perform(command, is_playing);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The control thread's pass: new observations, then the throttle's
    /// deferred value. `phones`: the sessions that said hello, with their
    /// artwork budgets.
    pub fn poll(&mut self, uptime: f64, wall: f64, phones: &[PhoneBudget]) -> Vec<SenderCommand> {
        let mut commands = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            let can_control = self.system.can_control();
            commands.extend(self.relay.event(event, can_control, uptime, wall, phones));
        }
        commands.extend(self.relay.tick(self.system.can_control(), uptime, wall, phones));
        commands
    }
}

impl Drop for MediaLink {
    fn drop(&mut self) {
        self.system.stop();
    }
}

/// The platform's media system (`Err`: none here, with the reason).
pub fn platform_media_system() -> Result<Box<dyn MediaSystem>, String> {
    #[cfg(target_os = "macos")]
    {
        crate::now_playing_macos::MacMediaSystem::new().map(|system| Box::new(system) as Box<dyn MediaSystem>)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // TODO: Windows GSMTC, Linux MPRIS.
        Err("media control is not available on this platform yet".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_proto::control::ControlProtocol;

    /// Sessions with the compact artwork budget (phones before version 6).
    fn budgets(ids: &[SessionId]) -> Vec<PhoneBudget> {
        ids.iter().map(|&id| (id, NowPlayingInfo::MAX_ARTWORK_BYTES)).collect()
    }

    fn snapshot(title: &str, playing: bool) -> AdapterSnapshot {
        AdapterSnapshot {
            bundle_identifier: Some("com.example.player".into()),
            title: Some(title.into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            is_playing: playing,
            duration: Some(200.0),
            elapsed_time: Some(10.0),
            timestamp: Some(1_000.0),
            artwork_base64: None,
        }
    }

    fn sample(title: &str, playing: bool) -> NowPlayingEvent {
        NowPlayingEvent::Sample(Box::new(NowPlayingSample {
            snapshot: Some(snapshot(title, playing)),
            artwork: None,
            compact_artwork: None,
            app: Some("Player".into()),
        }))
    }

    fn now_playing_of(commands: &[SenderCommand]) -> Vec<(SessionId, Option<NowPlayingInfo>)> {
        commands
            .iter()
            .filter_map(|c| match c {
                SenderCommand::Send(id, ControlMessage::NowPlaying(info)) => Some((*id, info.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fit_artwork_halves_until_it_fits() {
        let mut tried = Vec::new();
        let jpeg = fit_artwork(1_000, |pixels| {
            tried.push(pixels);
            Some(vec![0; pixels as usize * 10])
        });
        assert_eq!(tried, vec![200, 100]);
        assert_eq!(jpeg.map(|j| j.len()), Some(1_000));
    }

    #[test]
    fn fit_artwork_gives_up_below_the_minimum() {
        let mut tried = Vec::new();
        let jpeg = fit_artwork(10, |pixels| {
            tried.push(pixels);
            Some(vec![0; 1_000])
        });
        assert_eq!(tried, vec![200, 100]);
        assert_eq!(jpeg, None);
        assert_eq!(fit_artwork(10, |_| None), None);
    }

    /// A JPEG encoder stand-in: `bytes_per_pixel` bytes per pixel of the
    /// longer side, recording the sizes asked for.
    fn encoder(bytes_per_pixel: usize, tried: &mut Vec<u32>) -> impl FnMut(u32) -> Option<Vec<u8>> + '_ {
        move |pixels| {
            tried.push(pixels);
            Some(vec![0; pixels as usize * bytes_per_pixel])
        }
    }

    #[test]
    fn artwork_variants_encode_the_compact_copy_only_when_the_large_one_is_too_big() {
        // 200 px at 100 B/px: 20 000 B fits both budgets, one encode.
        let mut tried = Vec::new();
        let small = artwork_variants(encoder(100, &mut tried)).unwrap();
        assert_eq!(tried, vec![200]);
        assert_eq!(small.large.len(), 20_000);
        assert_eq!(small.compact.as_deref(), Some(small.large.as_slice()));
        // 200 px at 160 B/px: 32 000 B fits the large budget only; the
        // compact copy is the next size down (100 px, 16 000 B).
        let mut tried = Vec::new();
        let big = artwork_variants(encoder(160, &mut tried)).unwrap();
        assert_eq!(tried, vec![200, 200, 100]);
        assert_eq!(big.large.len(), 32_000);
        assert!(big.large.len() <= NowPlayingInfo::LARGE_ARTWORK_BYTES);
        assert_eq!(big.compact.as_ref().map(Vec::len), Some(16_000));
        // Nothing fits even the large budget at the smallest size.
        let mut tried = Vec::new();
        assert_eq!(artwork_variants(encoder(1_000, &mut tried)), None);
    }

    /// The same picture in two sizes: `large` (over the compact budget) and
    /// `compact`.
    fn sample_with_artwork(title: &str) -> NowPlayingEvent {
        NowPlayingEvent::Sample(Box::new(NowPlayingSample {
            snapshot: Some(snapshot(title, true)),
            artwork: Some(vec![1; NowPlayingInfo::MAX_ARTWORK_BYTES + 1_000]),
            compact_artwork: Some(vec![2; 1_000]),
            app: Some("Player".into()),
        }))
    }

    /// The artwork size in the first `nowPlaying` of `commands`.
    fn first_artwork_len(commands: &[SenderCommand]) -> Option<usize> {
        now_playing_of(commands).first()?.1.as_ref()?.artwork.as_ref().map(Vec::len)
    }

    fn hello_with(protocol_version: Option<i64>, expensive_path: Option<bool>) -> PhoneHello {
        let mut hello = PhoneHello::new("PHONE", "Phone", "Phone 1");
        hello.protocol_version = protocol_version;
        hello.expensive_path = expensive_path;
        hello
    }

    #[test]
    fn each_phone_gets_the_artwork_its_hello_allows() {
        let large_ok = hello_with(Some(ControlProtocol::LARGE_ARTWORK_VERSION), Some(false));
        let expensive = hello_with(Some(ControlProtocol::LARGE_ARTWORK_VERSION), Some(true));
        let older = hello_with(Some(ControlProtocol::LARGE_ARTWORK_VERSION - 1), Some(false));
        let unversioned = hello_with(None, None);
        let phones = [
            phone_budget(1, &large_ok),
            phone_budget(2, &expensive),
            phone_budget(3, &older),
            phone_budget(4, &unversioned),
        ];
        assert_eq!(
            phones,
            [
                (1, NowPlayingInfo::LARGE_ARTWORK_BYTES),
                (2, NowPlayingInfo::MAX_ARTWORK_BYTES),
                (3, NowPlayingInfo::MAX_ARTWORK_BYTES),
                (4, NowPlayingInfo::MAX_ARTWORK_BYTES),
            ]
        );
        let mut relay = NowPlayingRelay::new();
        let sent = now_playing_of(&relay.event(sample_with_artwork("A"), true, 10.0, 1_000.0, &phones));
        let artwork_len = |id: SessionId| {
            sent.iter().find(|(to, _)| *to == id).and_then(|(_, info)| info.as_ref()?.artwork.as_ref().map(Vec::len))
        };
        assert_eq!(artwork_len(1), Some(NowPlayingInfo::MAX_ARTWORK_BYTES + 1_000));
        for id in [2, 3, 4] {
            assert_eq!(artwork_len(id), Some(1_000), "phone {id}");
        }
        // A hello gets the same choice.
        assert_eq!(first_artwork_len(&relay.hello(phone_budget(5, &large_ok))), Some(NowPlayingInfo::MAX_ARTWORK_BYTES + 1_000));
        assert_eq!(first_artwork_len(&relay.hello(phone_budget(6, &expensive))), Some(1_000));
    }

    #[test]
    fn link_sizes_the_artwork_by_the_hello() {
        let fake = Fake::default();
        let mut link = MediaLink::start(Box::new(fake.clone()));
        let events = fake.events.lock().unwrap().clone().unwrap();
        events.send(sample_with_artwork("A")).unwrap();
        link.poll(10.0, 1_000.0, &[]);
        let large_ok = ControlMessage::Hello(hello_with(Some(ControlProtocol::LARGE_ARTWORK_VERSION), Some(false)));
        assert_eq!(first_artwork_len(&link.message(1, &large_ok, true)), Some(NowPlayingInfo::MAX_ARTWORK_BYTES + 1_000));
        assert_eq!(first_artwork_len(&link.message(2, &hello(), true)), Some(1_000));
    }

    #[test]
    fn artwork_cache_recomputes_only_on_change() {
        let mut cache = ArtworkCache::default();
        let mut with_art = snapshot("A", true);
        with_art.artwork_base64 = Some("AQID".into()); // [1, 2, 3]
        let calls = std::cell::Cell::new(0);
        let thumb = |data: &[u8]| {
            calls.set(calls.get() + 1);
            Some(ArtworkVariants { large: data.iter().rev().copied().collect(), compact: Some(vec![3]) })
        };
        let expected = Some(ArtworkVariants { large: vec![3, 2, 1], compact: Some(vec![3]) });
        assert_eq!(cache.get(Some(&with_art), thumb), expected);
        assert_eq!(cache.get(Some(&with_art), thumb), expected);
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.get(None, thumb), None);
        let mut broken = with_art.clone();
        broken.artwork_base64 = Some("AQI".into()); // not padded: invalid
        assert_eq!(cache.get(Some(&broken), thumb), None);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn make_info_matches_swift() {
        let s = NowPlayingSample {
            snapshot: Some(snapshot("Song", true)),
            artwork: Some(vec![9]),
            compact_artwork: Some(vec![9]),
            app: Some("P".into()),
        };
        let info = make_info(&s, true, 1_005.0).unwrap();
        assert_eq!(info.title, "Song");
        assert_eq!(info.artist.as_deref(), Some("Artist"));
        assert_eq!(info.album.as_deref(), Some("Album"));
        assert_eq!(info.app.as_deref(), Some("P"));
        assert!(info.is_playing && info.can_control);
        assert_eq!(info.duration, Some(200.0));
        assert_eq!(info.elapsed, Some(15.0));
        assert_eq!(info.artwork, Some(vec![9]));
        let mut live = s.clone();
        live.snapshot.as_mut().unwrap().duration = Some(0.0);
        assert_eq!(make_info(&live, false, 1_005.0).unwrap().duration, None);
        assert_eq!(make_info(&NowPlayingSample::default(), true, 0.0), None);
    }

    #[test]
    fn sends_on_change_to_every_phone_and_dedupes() {
        let mut relay = NowPlayingRelay::new();
        let sent = relay.event(sample("A", true), true, 10.0, 1_000.0, &budgets(&[1, 2]));
        let sent = now_playing_of(&sent);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, 1);
        assert_eq!(sent[1].0, 2);
        assert_eq!(sent[0].1.as_ref().unwrap().title, "A");
        // The same track, position merely advancing: nothing.
        assert!(relay.event(sample("A", true), true, 12.0, 1_002.0, &budgets(&[1, 2])).is_empty());
        assert!(relay.tick(true, 13.0, 1_003.0, &budgets(&[1, 2])).is_empty());
        // Paused: sent.
        let paused = now_playing_of(&relay.event(sample("A", false), true, 14.0, 1_004.0, &budgets(&[1])));
        assert_eq!(paused.len(), 1);
        assert!(!paused[0].1.as_ref().unwrap().is_playing);
        // Nothing plays: an explicit null.
        let none = relay.event(NowPlayingEvent::Sample(Box::default()), true, 20.0, 1_010.0, &budgets(&[1]));
        assert_eq!(now_playing_of(&none), vec![(1, None)]);
    }

    #[test]
    fn burst_is_deferred_and_flushed() {
        let mut relay = NowPlayingRelay::new();
        assert_eq!(relay.event(sample("A", true), true, 10.0, 1_000.0, &budgets(&[1])).len(), 1);
        assert!(relay.event(sample("B", true), true, 10.1, 1_000.0, &budgets(&[1])).is_empty());
        assert!(relay.event(sample("C", true), true, 10.2, 1_000.0, &budgets(&[1])).is_empty());
        assert!(relay.tick(true, 10.4, 1_000.0, &budgets(&[1])).is_empty());
        let flushed = now_playing_of(&relay.tick(true, 10.5, 1_000.0, &budgets(&[1])));
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].1.as_ref().unwrap().title, "C");
        assert!(relay.tick(true, 11.0, 1_000.0, &budgets(&[1])).is_empty());
    }

    #[test]
    fn hello_gets_the_current_value() {
        let mut relay = NowPlayingRelay::new();
        // Nothing observed yet: nothing sent.
        assert!(relay.hello((7, NowPlayingInfo::MAX_ARTWORK_BYTES)).is_empty());
        relay.event(sample("A", true), true, 10.0, 1_000.0, &[]);
        let first = now_playing_of(&relay.hello((7, NowPlayingInfo::MAX_ARTWORK_BYTES)));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, 7);
        assert_eq!(first[0].1.as_ref().unwrap().title, "A");
        // A pending (deferred) value wins over the last one sent.
        relay.event(sample("B", true), true, 10.1, 1_000.0, &[]);
        assert_eq!(now_playing_of(&relay.hello((8, NowPlayingInfo::MAX_ARTWORK_BYTES)))[0].1.as_ref().unwrap().title, "B");
        // Nothing plays: the phone learns that too.
        let mut quiet = NowPlayingRelay::new();
        quiet.event(NowPlayingEvent::Sample(Box::default()), true, 1.0, 1.0, &[]);
        assert_eq!(now_playing_of(&quiet.hello((3, NowPlayingInfo::MAX_ARTWORK_BYTES))), vec![(3, None)]);
    }

    #[test]
    fn unavailable_sends_null_and_keeps_the_reason() {
        let mut relay = NowPlayingRelay::new();
        relay.event(sample("A", true), true, 10.0, 1_000.0, &budgets(&[1]));
        let sent = relay.event(NowPlayingEvent::Unavailable("gone".into()), true, 11.0, 1_000.0, &budgets(&[1]));
        assert_eq!(now_playing_of(&sent), vec![(1, None)]);
        assert_eq!(relay.problem(), Some("gone"));
        relay.event(sample("A", true), true, 12.0, 1_000.0, &budgets(&[1]));
        assert_eq!(relay.problem(), None);
    }

    #[test]
    fn can_control_change_republishes() {
        let mut relay = NowPlayingRelay::new();
        relay.event(sample("A", true), true, 10.0, 1_000.0, &budgets(&[1]));
        let sent = now_playing_of(&relay.tick(false, 12.0, 1_002.0, &budgets(&[1])));
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].1.as_ref().unwrap().can_control);
        assert!(relay.tick(false, 13.0, 1_003.0, &budgets(&[1])).is_empty());
    }

    type Performed = Vec<(MediaCommand, Option<bool>)>;

    /// A [`MediaSystem`] that records what it is asked to do.
    #[derive(Clone, Default)]
    struct Fake {
        events: std::sync::Arc<std::sync::Mutex<Option<Sender<NowPlayingEvent>>>>,
        performed: std::sync::Arc<std::sync::Mutex<Performed>>,
        stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl MediaSystem for Fake {
        fn start(&mut self, events: Sender<NowPlayingEvent>) {
            *self.events.lock().unwrap() = Some(events);
        }
        fn perform(&mut self, command: MediaCommand, is_playing: Option<bool>) {
            self.performed.lock().unwrap().push((command, is_playing));
        }
        fn can_control(&self) -> bool {
            true
        }
        fn stop(&mut self) {
            self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn hello() -> ControlMessage {
        ControlMessage::Hello(bridge_proto::control::PhoneHello::new("PHONE", "Phone", "Phone 1"))
    }

    #[test]
    fn link_sends_on_hello_and_change_and_dispatches_media() {
        let fake = Fake::default();
        let mut link = MediaLink::start(Box::new(fake.clone()));
        // Passes before anything is known send nothing, and a hello then
        // gets nothing either (no `null` from a `canControl` "change").
        assert!(link.poll(9.0, 999.0, &budgets(&[1])).is_empty());
        assert!(link.poll(9.5, 999.5, &budgets(&[1])).is_empty());
        assert!(link.message(1, &hello(), true).is_empty());
        let events = fake.events.lock().unwrap().clone().unwrap();
        events.send(sample("A", true)).unwrap();
        let sent = now_playing_of(&link.poll(10.0, 1_000.0, &budgets(&[1])));
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1.as_ref().unwrap().title, "A");
        // Deduped: the same observation again.
        events.send(sample("A", true)).unwrap();
        assert!(link.poll(11.0, 1_001.0, &budgets(&[1])).is_empty());
        // A second phone's hello gets the current value.
        let second = now_playing_of(&link.message(2, &hello(), true));
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, 2);
        // A hello that did not register (no session) gets nothing.
        assert!(link.message(3, &hello(), false).is_empty());
        // Media commands are carried out with the play state, not before hello.
        assert!(link.message(1, &ControlMessage::Media(MediaCommand::Pause), true).is_empty());
        link.message(4, &ControlMessage::Media(MediaCommand::NextTrack), false);
        assert_eq!(*fake.performed.lock().unwrap(), vec![(MediaCommand::Pause, Some(true))]);
        // Other messages are not its business.
        assert!(link.message(1, &ControlMessage::SetMuted(true), true).is_empty());
        drop(link);
        assert!(fake.stopped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn media_needs_hello_and_reports_play_state() {
        let mut relay = NowPlayingRelay::new();
        assert_eq!(relay.media(MediaCommand::Play, false), None);
        assert_eq!(relay.media(MediaCommand::Play, true), Some((MediaCommand::Play, None)));
        relay.event(sample("A", true), true, 10.0, 1_000.0, &[]);
        assert_eq!(relay.media(MediaCommand::Pause, true), Some((MediaCommand::Pause, Some(true))));
        assert_eq!(relay.media(MediaCommand::NextTrack, false), None);
    }
}
