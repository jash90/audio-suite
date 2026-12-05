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
//!   artwork thumbnail (Swift `ArtworkThumbnail`: 600 px, quality before
//!   pixels): a large copy and a compact one per picture; each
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

/// A short key that changes with the artwork bytes.
pub fn artwork_key(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}-{}", hasher.finish(), bytes.len())
}

/// Swift `ArtworkThumbnail.targetPixels`: the longest side the ladder
/// starts from (the phone's 196 pt artwork card is about 600 px on a 3x
/// screen).
pub const ARTWORK_PIXELS: u32 = 600;
/// Swift `ArtworkThumbnail.minimumPixels`: the ladder never shrinks below it.
pub const ARTWORK_MIN_PIXELS: u32 = 64;
/// Swift `ArtworkThumbnail.qualities`: the JPEG qualities tried at each size,
/// in order, before the size shrinks.
pub const ARTWORK_QUALITIES: [f64; 3] = [0.7, 0.5, 0.35];

/// What [`fit_artwork`] needs from an image backend (ImageIO on macOS, a
/// stand-in in tests).
pub trait ArtworkSource {
    /// A decoded thumbnail, made once per size and encoded at each quality.
    type Thumbnail;
    /// The longest side of the source in pixels (0: unknown).
    fn longest_side(&self) -> u32;
    /// The source bytes when they may be sent as they are: a JPEG with no
    /// EXIF rotation (orientation 1 or none). Size and budget are checked by
    /// [`fit_artwork`].
    fn as_is(&self) -> Option<&[u8]>;
    /// The picture scaled so its longest side is at most `pixels` (never
    /// upscaled, EXIF orientation applied, aspect ratio kept).
    fn thumbnail(&self, pixels: u32) -> Option<Self::Thumbnail>;
    /// `thumbnail` as a JPEG at `quality` (0...1).
    fn encode(&self, thumbnail: &Self::Thumbnail, quality: f64) -> Option<Vec<u8>>;
}

/// Swift `ArtworkThumbnail.jpeg(from:maxBytes:)`: a JPEG of at most
/// `max_bytes` whose longest side is at most [`ARTWORK_PIXELS`].
///
/// - A JPEG source already within the size and the budget (and upright) is
///   returned as is: a browser hands MediaRemote about 150 px, which is not
///   re-encoded once more.
/// - Otherwise the ladder keeps pixels before quality: it starts at the
///   source's longest side capped at [`ARTWORK_PIXELS`] (600 px when the
///   size is unknown; never upscaled), tries every quality of
///   [`ARTWORK_QUALITIES`] at that size, and only then shrinks by a quarter
///   (`p * 3 / 4`, at least [`ARTWORK_MIN_PIXELS`]): 600, 450, 337, 252,
///   189, 141, 105, 78, 64.
///
/// `None`: `max_bytes` is 0, a thumbnail or an encode fails, or not even
/// [`ARTWORK_MIN_PIXELS`] at the lowest quality fits.
pub fn fit_artwork<S: ArtworkSource + ?Sized>(source: &S, max_bytes: usize) -> Option<Vec<u8>> {
    if max_bytes == 0 {
        return None;
    }
    let longest = source.longest_side();
    if let Some(data) = source.as_is() {
        if longest > 0 && longest <= ARTWORK_PIXELS && data.len() <= max_bytes {
            return Some(data.to_vec());
        }
    }
    let mut pixels = if longest > 0 { longest.min(ARTWORK_PIXELS) } else { ARTWORK_PIXELS };
    loop {
        let thumbnail = source.thumbnail(pixels)?;
        for quality in ARTWORK_QUALITIES {
            let jpeg = source.encode(&thumbnail, quality)?;
            if jpeg.len() <= max_bytes {
                return Some(jpeg);
            }
        }
        if pixels <= ARTWORK_MIN_PIXELS {
            return None;
        }
        pixels = ARTWORK_MIN_PIXELS.max(pixels * 3 / 4);
    }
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
/// within [`NowPlayingInfo::MAX_ARTWORK_BYTES`] (a second ladder from the
/// top, run only when the large copy does not fit it). `None`: not even the
/// large budget fits.
pub fn artwork_variants<S: ArtworkSource + ?Sized>(source: &S) -> Option<ArtworkVariants> {
    let large = fit_artwork(source, NowPlayingInfo::LARGE_ARTWORK_BYTES)?;
    let compact = if large.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES {
        Some(large.clone())
    } else {
        fit_artwork(source, NowPlayingInfo::MAX_ARTWORK_BYTES)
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

    /// Whether the system can carry out a phone's command right now.
    pub fn can_control(&self) -> bool {
        self.system.can_control()
    }

    /// A message from session `id`, after `SenderController::handle` saw it
    /// (`has_hello`: the session has said hello by now). A hello gets the
    /// current Now Playing value (after the controller's status, as in
    /// Swift); a `media` command is carried out.
    pub fn message(&mut self, id: SessionId, message: &ControlMessage, has_hello: bool) -> Vec<SenderCommand> {
        match message {
            ControlMessage::Hello(hello) if has_hello => self.relay.hello(phone_budget(id, hello)),
            ControlMessage::Media(command) => {
                if has_hello {
                    self.perform(*command);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Carries out `command` on this computer's player, with the current
    /// play state: a phone's `media` after its hello, or a button of this
    /// computer's own window (no phone needed).
    pub fn perform(&mut self, command: MediaCommand) {
        if let Some((command, is_playing)) = self.relay.media(command, true) {
            self.system.perform(command, is_playing);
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

    /// An [`ArtworkSource`] stand-in: `bytes(pixels, quality)` is the size
    /// of the JPEG it encodes; records every thumbnail and encode asked for.
    struct FakeSource {
        longest: u32,
        as_is: Option<Vec<u8>>,
        bytes: Box<dyn Fn(u32, f64) -> Option<usize>>,
        thumbnails: std::cell::RefCell<Vec<u32>>,
        encodes: std::cell::RefCell<Vec<(u32, f64)>>,
    }

    impl FakeSource {
        fn new(longest: u32, bytes: impl Fn(u32, f64) -> Option<usize> + 'static) -> Self {
            Self {
                longest,
                as_is: None,
                bytes: Box::new(bytes),
                thumbnails: Default::default(),
                encodes: Default::default(),
            }
        }

        /// `p * p * q / 10` bytes, rounded: 600 px is 25 200 / 18 000 / 12 600 B at
        /// q 0.7 / 0.5 / 0.35, 450 px is 14 175 / 10 125 / 7 088 B.
        fn area(longest: u32) -> Self {
            Self::new(longest, |p, q| Some((f64::from(p * p) * q / 10.0).round() as usize))
        }

        fn thumbnails(&self) -> Vec<u32> {
            self.thumbnails.borrow().clone()
        }

        fn encodes(&self) -> Vec<(u32, f64)> {
            self.encodes.borrow().clone()
        }
    }

    impl ArtworkSource for FakeSource {
        type Thumbnail = u32;

        fn longest_side(&self) -> u32 {
            self.longest
        }

        fn as_is(&self) -> Option<&[u8]> {
            self.as_is.as_deref()
        }

        fn thumbnail(&self, pixels: u32) -> Option<u32> {
            self.thumbnails.borrow_mut().push(pixels);
            (pixels > 0).then_some(pixels)
        }

        fn encode(&self, pixels: &u32, quality: f64) -> Option<Vec<u8>> {
            self.encodes.borrow_mut().push((*pixels, quality));
            (self.bytes)(*pixels, quality).map(|n| vec![0; n])
        }
    }

    /// Every (size, quality) of rungs `sizes`, in the order Swift tries them.
    fn rungs(sizes: &[u32]) -> Vec<(u32, f64)> {
        sizes.iter().flat_map(|&p| [(p, 0.7), (p, 0.5), (p, 0.35)]).collect()
    }

    #[test]
    fn fit_artwork_tries_every_quality_before_shrinking_by_a_quarter() {
        // Only 450 px at q 0.5 (10 125 B) meets 11 000 B.
        let source = FakeSource::area(1_000);
        let jpeg = fit_artwork(&source, 11_000).unwrap();
        assert_eq!(jpeg.len(), 10_125);
        assert_eq!(source.thumbnails(), vec![600, 450]);
        assert_eq!(source.encodes(), vec![(600, 0.7), (600, 0.5), (600, 0.35), (450, 0.7), (450, 0.5)]);
    }

    #[test]
    fn fit_artwork_prefers_the_larger_size_at_a_lower_quality() {
        // 450 px at q 0.7 (14 175 B) would fit 15 000 B, but 600 px at
        // q 0.35 (12 600 B) is tried first and wins.
        let source = FakeSource::area(1_000);
        let jpeg = fit_artwork(&source, 15_000).unwrap();
        assert_eq!(jpeg.len(), 12_600);
        assert_eq!(source.thumbnails(), vec![600]);
        assert_eq!(source.encodes(), rungs(&[600]));
    }

    /// The sizes Swift `ArtworkThumbnail.jpeg` tries, worked out by hand from
    /// its code (`pixels = longest > 0 ? min(600, longest) : 600`, then
    /// `pixels = max(64, pixels * 3 / 4)` while `pixels > 64`), with the
    /// qualities 0.7, 0.5, 0.35 at each: literals, not the Rust ladder.
    #[test]
    fn ladder_matches_swift_sizes_and_qualities() {
        let cases: [(u32, &[u32]); 6] = [
            (1_280, &[600, 450, 337, 252, 189, 141, 105, 78, 64]),
            (600, &[600, 450, 337, 252, 189, 141, 105, 78, 64]),
            (0, &[600, 450, 337, 252, 189, 141, 105, 78, 64]),
            (300, &[300, 225, 168, 126, 94, 70, 64]),
            (150, &[150, 112, 84, 64]),
            (40, &[40]),
        ];
        for (longest, sizes) in cases {
            let source = FakeSource::new(longest, |_, _| Some(1_000_000));
            assert_eq!(fit_artwork(&source, 1_000), None, "longest {longest}");
            assert_eq!(source.thumbnails(), sizes, "longest {longest}");
            assert_eq!(source.encodes(), rungs(sizes), "longest {longest}");
        }
    }

    #[test]
    fn fit_artwork_never_upscales_a_small_source() {
        // A 150 px PNG (no pass-through) is encoded at its own size.
        let source = FakeSource::area(150);
        let jpeg = fit_artwork(&source, NowPlayingInfo::LARGE_ARTWORK_BYTES).unwrap();
        assert_eq!(jpeg.len(), 1_575);
        assert_eq!(source.thumbnails(), vec![150]);
    }

    #[test]
    fn fit_artwork_sends_a_jpeg_within_size_and_budget_as_is() {
        let mut source = FakeSource::area(150);
        source.as_is = Some(vec![7; 3_000]);
        assert_eq!(fit_artwork(&source, NowPlayingInfo::MAX_ARTWORK_BYTES), Some(vec![7; 3_000]));
        assert!(source.thumbnails().is_empty());
        // Exactly at the size and the budget still passes.
        let mut source = FakeSource::area(ARTWORK_PIXELS);
        source.as_is = Some(vec![7; 3_000]);
        assert_eq!(fit_artwork(&source, 3_000), Some(vec![7; 3_000]));
        assert!(source.encodes().is_empty());
    }

    #[test]
    fn fit_artwork_re_encodes_a_jpeg_too_large_in_size_or_bytes() {
        // Over 600 px: the ladder from 600 px.
        let mut source = FakeSource::area(700);
        source.as_is = Some(vec![7; 3_000]);
        assert_eq!(fit_artwork(&source, 30_000).map(|j| j.len()), Some(25_200));
        assert_eq!(source.thumbnails(), vec![600]);
        // Over the budget: the ladder from the source's own 500 px.
        let mut source = FakeSource::area(500);
        source.as_is = Some(vec![7; 30_000]);
        assert_eq!(fit_artwork(&source, 20_000).map(|j| j.len()), Some(17_500));
        assert_eq!(source.thumbnails(), vec![500]);
        // Unknown size: never passed through.
        let mut source = FakeSource::area(0);
        source.as_is = Some(vec![7; 3_000]);
        assert_eq!(fit_artwork(&source, 30_000).map(|j| j.len()), Some(25_200));
    }

    #[test]
    fn fit_artwork_fails_on_a_zero_budget_or_a_backend_failure() {
        let source = FakeSource::area(600);
        assert_eq!(fit_artwork(&source, 0), None);
        assert!(source.thumbnails().is_empty());
        // An encode failure ends the ladder at once (no smaller size).
        let source = FakeSource::new(600, |_, q| (q > 0.6).then_some(1_000_000));
        assert_eq!(fit_artwork(&source, 1_000), None);
        assert_eq!(source.encodes(), vec![(600, 0.7), (600, 0.5)]);
        // So does a thumbnail failure.
        let source = FakeSource::area(600);
        assert_eq!(fit_artwork(&WithoutThumbnails(&source), NowPlayingInfo::LARGE_ARTWORK_BYTES), None);
        assert!(source.encodes().is_empty());
    }

    /// A source whose thumbnails always fail.
    struct WithoutThumbnails<'a>(&'a FakeSource);

    impl ArtworkSource for WithoutThumbnails<'_> {
        type Thumbnail = u32;

        fn longest_side(&self) -> u32 {
            self.0.longest_side()
        }

        fn as_is(&self) -> Option<&[u8]> {
            None
        }

        fn thumbnail(&self, _: u32) -> Option<u32> {
            None
        }

        fn encode(&self, pixels: &u32, quality: f64) -> Option<Vec<u8>> {
            self.0.encode(pixels, quality)
        }
    }

    #[test]
    fn artwork_variants_encode_the_compact_copy_only_when_the_large_one_is_too_big() {
        // 450 px source: 14 175 B at q 0.7 fits both budgets, one encode.
        let small = FakeSource::area(450);
        let variants = artwork_variants(&small).unwrap();
        assert_eq!(small.encodes(), vec![(450, 0.7)]);
        assert_eq!(variants.large.len(), 14_175);
        assert_eq!(variants.compact.as_deref(), Some(variants.large.as_slice()));
        // `p * p * q / 8`: 600 px is 31 500 B at q 0.7 (large budget only);
        // the compact ladder starts again at 600 px q 0.7 and stops at q 0.5
        // (22 500 B).
        let big = FakeSource::new(1_000, |p, q| Some((f64::from(p * p) * q / 8.0).round() as usize));
        let variants = artwork_variants(&big).unwrap();
        assert_eq!(big.encodes(), vec![(600, 0.7), (600, 0.7), (600, 0.5)]);
        assert_eq!(big.thumbnails(), vec![600, 600]);
        assert_eq!(variants.large.len(), 31_500);
        assert_eq!(variants.compact.as_ref().map(Vec::len), Some(22_500));
        // Nothing fits even the large budget at the smallest size.
        let huge = FakeSource::new(1_000, |_, _| Some(1_000_000));
        assert_eq!(artwork_variants(&huge), None);
    }

    #[test]
    fn artwork_variants_pass_a_large_jpeg_through_and_re_encode_the_compact_copy() {
        // A 500 px, 30 000 B JPEG: as is for the large budget, over the
        // compact one, so the compact copy comes from the ladder at 500 px.
        let mut source = FakeSource::area(500);
        source.as_is = Some(vec![7; 30_000]);
        let variants = artwork_variants(&source).unwrap();
        assert_eq!(variants.large, vec![7; 30_000]);
        assert_eq!(variants.compact.as_ref().map(Vec::len), Some(17_500));
        assert_eq!(source.encodes(), vec![(500, 0.7)]);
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
        // This computer's own buttons need no phone.
        link.perform(MediaCommand::PreviousTrack);
        assert_eq!(fake.performed.lock().unwrap().last(), Some(&(MediaCommand::PreviousTrack, Some(true))));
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
