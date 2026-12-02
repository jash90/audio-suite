//! Playback control of the Mac from the iPhone (control protocol version 2),
//! ported from Swift `MediaControl.swift`.
//!
//! Phone → Mac: `ControlMessage::Media(MediaCommand)`. Mac → phone:
//! `ControlMessage::NowPlaying(Option<NowPlayingInfo>)`, sent on change
//! (throttled by [`NowPlayingThrottle`]) and right after a phone's hello.
//! The phone sends `media` only to a Mac that reported version 2 or later.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::arbiter::Source;
use crate::control::{swift_json, ControlMessage, ControlProtocol, ControlProtocolError, PhoneHello};

/// A playback command for the Mac's Now Playing app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaCommand {
    Play,
    Pause,
    TogglePlayPause,
    NextTrack,
    PreviousTrack,
}

impl MediaCommand {
    /// Swift `allCases` order.
    pub const ALL: [MediaCommand; 5] = [
        MediaCommand::Play,
        MediaCommand::Pause,
        MediaCommand::TogglePlayPause,
        MediaCommand::NextTrack,
        MediaCommand::PreviousTrack,
    ];
}

/// What plays on a Mac. Fields are declared in Swift's sorted key order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The player's display name ("Music", "Spotify", "Google Chrome").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// JPEG, at most [`NowPlayingInfo::MAX_ARTWORK_BYTES`], or
    /// [`NowPlayingInfo::LARGE_ARTWORK_BYTES`] for a phone that takes it
    /// ([`NowPlayingInfo::artwork_limit`]); base64 on the wire.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "swift_json::optional_base64"
    )]
    pub artwork: Option<Vec<u8>>,
    /// The Mac can send playback commands right now.
    pub can_control: bool,
    /// Track length, seconds (`None`: unknown / live).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "swift_json::optional_f64"
    )]
    pub duration: Option<f64>,
    /// Position when the message was built, seconds.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "swift_json::optional_f64"
    )]
    pub elapsed: Option<f64>,
    pub is_playing: bool,
    pub title: String,
}

impl NowPlayingInfo {
    /// Artwork every phone gets: keeps a `nowPlaying` frame far below
    /// `MAX_FRAME_BYTES`.
    pub const MAX_ARTWORK_BYTES: usize = 24 * 1024;
    /// Artwork for a phone at [`ControlProtocol::LARGE_ARTWORK_VERSION`] or
    /// later on an inexpensive path. Base64 (≈ 53.3 KiB, plus about 1.6 % for
    /// the escaped `/`) still leaves ≈ 9.8 KiB of the 64 KiB frame;
    /// [`NowPlayingInfo::outgoing`] checks the real frame anyway.
    pub const LARGE_ARTWORK_BYTES: usize = 40 * 1024;

    /// The artwork budget for one phone: [`Self::LARGE_ARTWORK_BYTES`] when
    /// its hello reports [`ControlProtocol::LARGE_ARTWORK_VERSION`] or later
    /// and its path is not expensive, else [`Self::MAX_ARTWORK_BYTES`].
    pub fn artwork_limit(hello: Option<&PhoneHello>) -> usize {
        match hello {
            Some(hello)
                if hello.protocol_version.unwrap_or(1) >= ControlProtocol::LARGE_ARTWORK_VERSION
                    && hello.expensive_path != Some(true) =>
            {
                Self::LARGE_ARTWORK_BYTES
            }
            _ => Self::MAX_ARTWORK_BYTES,
        }
    }

    /// This value as one phone receives it: `artwork` when it fits `limit`,
    /// else `compact_artwork` (the same picture within
    /// [`Self::MAX_ARTWORK_BYTES`]) when that fits, else none. The artwork is
    /// also dropped when the whole frame would exceed
    /// [`ControlProtocol::MAX_FRAME_BYTES`] (a peer closes the connection on
    /// an oversized frame).
    pub fn outgoing(&self, limit: usize, compact_artwork: Option<&[u8]>) -> NowPlayingInfo {
        let mut info = self.clone();
        let candidates: Vec<Vec<u8>> = [self.artwork.as_deref(), compact_artwork]
            .into_iter()
            .flatten()
            .filter(|artwork| artwork.len() <= limit)
            .map(<[u8]>::to_vec)
            .collect();
        for candidate in candidates {
            info.artwork = Some(candidate);
            if ControlMessage::NowPlaying(Some(info.clone())).payload().len()
                <= ControlProtocol::MAX_FRAME_BYTES
            {
                return info;
            }
        }
        info.artwork = None;
        info
    }

    /// Swift `init` with its defaults: optionals `None`, `can_control` true.
    pub fn new(title: impl Into<String>, is_playing: bool) -> Self {
        Self {
            album: None,
            app: None,
            artist: None,
            artwork: None,
            can_control: true,
            duration: None,
            elapsed: None,
            is_playing,
            title: title.into(),
        }
    }

    /// Everything but the position, which moves on its own while playing.
    fn same_track_and_state(&self, other: &NowPlayingInfo) -> bool {
        let mut mine = self.clone();
        let mut theirs = other.clone();
        mine.elapsed = None;
        theirs.elapsed = None;
        mine == theirs
    }
}

// MARK: - Mac side: throttling

/// What [`NowPlayingThrottle::offer`] decided.
#[derive(Clone, Debug, PartialEq)]
pub enum ThrottleDecision {
    Send(Option<NowPlayingInfo>),
    /// Changed, but too soon: call `due` at this uptime.
    Deferred {
        until: f64,
    },
    Unchanged,
}

/// Decides when the Mac sends `nowPlaying`: at once on a real change, at
/// most once per `min_interval` (a burst collapses into its last value),
/// never for the position merely advancing. Times are caller-supplied
/// seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlayingThrottle {
    pub min_interval: f64,
    /// A position this far from the extrapolated one is a seek.
    pub seek_tolerance: f64,
    last_sent: Option<Option<NowPlayingInfo>>,
    last_sent_at: f64,
    pending: Option<Option<NowPlayingInfo>>,
}

impl Default for NowPlayingThrottle {
    fn default() -> Self {
        Self::new(0.5, 2.0)
    }
}

impl NowPlayingThrottle {
    pub fn new(min_interval: f64, seek_tolerance: f64) -> Self {
        Self {
            min_interval,
            seek_tolerance,
            last_sent: None,
            last_sent_at: f64::NEG_INFINITY,
            pending: None,
        }
    }

    /// A new observation of the Mac's Now Playing state.
    pub fn offer(&mut self, info: Option<NowPlayingInfo>, now: f64) -> ThrottleDecision {
        if !self.is_change(info.as_ref(), now) {
            self.pending = None;
            return ThrottleDecision::Unchanged;
        }
        if now - self.last_sent_at >= self.min_interval {
            return ThrottleDecision::Send(self.mark_sent(info, now));
        }
        self.pending = Some(info);
        ThrottleDecision::Deferred {
            until: self.last_sent_at + self.min_interval,
        }
    }

    /// The deferred value once its time has come (`None`: nothing to send).
    pub fn due(&mut self, now: f64) -> Option<Option<NowPlayingInfo>> {
        if self.pending.is_none() || now - self.last_sent_at < self.min_interval {
            return None;
        }
        let value = self.pending.take()?;
        Some(self.mark_sent(value, now))
    }

    /// The last value sent (or pending); `None` before the first.
    pub fn current(&self) -> Option<Option<NowPlayingInfo>> {
        self.pending.clone().or_else(|| self.last_sent.clone())
    }

    fn mark_sent(&mut self, info: Option<NowPlayingInfo>, now: f64) -> Option<NowPlayingInfo> {
        self.last_sent = Some(info.clone());
        self.last_sent_at = now;
        self.pending = None;
        info
    }

    fn is_change(&self, info: Option<&NowPlayingInfo>, now: f64) -> bool {
        let Some(last_sent) = &self.last_sent else {
            return true;
        };
        match (last_sent, info) {
            (None, None) => false,
            (None, _) | (_, None) => true,
            (Some(old), Some(new)) => {
                if !old.same_track_and_state(new) {
                    return true;
                }
                match (old.elapsed, new.elapsed) {
                    (Some(old_elapsed), Some(new_elapsed)) => {
                        let advance = if old.is_playing {
                            now - self.last_sent_at
                        } else {
                            0.0
                        };
                        (new_elapsed - (old_elapsed + advance)).abs() > self.seek_tolerance
                    }
                    (old_elapsed, new_elapsed) => old_elapsed.is_none() != new_elapsed.is_none(),
                }
            }
        }
    }
}

// MARK: - Mac side: mediaremote-adapter output

/// One payload value of the adapter (Swift `JSONValue`).
#[derive(Clone, Debug, PartialEq)]
enum AdapterValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Other,
}

impl AdapterValue {
    fn from_json(value: Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(number) => number.as_f64().map_or(Self::Other, Self::Number),
            Value::String(text) => Self::String(text),
            Value::Array(_) | Value::Object(_) => Self::Other,
        }
    }

    fn string(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            _ => None,
        }
    }

    fn bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::Number(value) => Some(*value != 0.0),
            _ => None,
        }
    }
}

/// The merged adapter state, decoded (Swift
/// `MediaRemoteAdapterStream.Snapshot`). `timestamp` is seconds since the
/// Unix epoch.
#[derive(Clone, Debug, PartialEq)]
pub struct AdapterSnapshot {
    pub bundle_identifier: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub is_playing: bool,
    pub duration: Option<f64>,
    /// Position at `timestamp`.
    pub elapsed_time: Option<f64>,
    pub timestamp: Option<f64>,
    /// Base64 artwork as the adapter sent it.
    pub artwork_base64: Option<String>,
}

impl AdapterSnapshot {
    /// The artwork bytes (Swift `Data(base64Encoded:)`: `None` for missing
    /// or invalid base64).
    pub fn artwork_data(&self) -> Option<Vec<u8>> {
        swift_json::optional_base64::decode(self.artwork_base64.as_deref()?)
    }

    /// Position at `now` (Unix seconds), extrapolated while playing.
    pub fn elapsed(&self, now: f64) -> Option<f64> {
        let elapsed_time = self.elapsed_time?;
        let (true, Some(timestamp)) = (self.is_playing, self.timestamp) else {
            return Some(elapsed_time);
        };
        let position = elapsed_time + (now - timestamp).max(0.0);
        match self.duration {
            Some(duration) if duration > 0.0 => Some(position.min(duration)),
            _ => Some(position),
        }
    }
}

/// Parses the line-delimited JSON of `mediaremote-adapter.pl … stream`:
/// every line is `{"type":"data","diff":Bool,"payload":{…}}`; a non-diff
/// payload replaces the state, a diff payload updates it (a `null` value
/// removes the key).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaRemoteAdapterStream {
    state: HashMap<String, AdapterValue>,
}

#[derive(Deserialize)]
struct AdapterMessage {
    #[serde(rename = "type")]
    kind: String,
    diff: bool,
    payload: serde_json::Map<String, Value>,
}

impl MediaRemoteAdapterStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one line; returns the new snapshot (`None`: nothing plays, i.e.
    /// no title), or errors for a line that is not an adapter data message
    /// (the state is then left alone).
    pub fn consume(
        &mut self,
        line: &[u8],
    ) -> Result<Option<AdapterSnapshot>, ControlProtocolError> {
        let value: Value =
            serde_json::from_slice(line).map_err(|_| ControlProtocolError::Malformed)?;
        if !value.is_object() {
            return Err(ControlProtocolError::Malformed);
        }
        let message: AdapterMessage =
            serde_json::from_value(value).map_err(|_| ControlProtocolError::Malformed)?;
        if message.kind != "data" {
            return Err(ControlProtocolError::Malformed);
        }
        let entries = message
            .payload
            .into_iter()
            .map(|(key, value)| (key, AdapterValue::from_json(value)));
        if message.diff {
            for (key, value) in entries {
                if value == AdapterValue::Null {
                    self.state.remove(&key);
                } else {
                    self.state.insert(key, value);
                }
            }
        } else {
            self.state = entries
                .filter(|(_, value)| *value != AdapterValue::Null)
                .collect();
        }
        Ok(self.snapshot())
    }

    pub fn snapshot(&self) -> Option<AdapterSnapshot> {
        let string = |key: &str| {
            self.state
                .get(key)
                .and_then(AdapterValue::string)
                .map(str::to_owned)
        };
        let non_empty = |key: &str| string(key).filter(|text| !text.is_empty());
        let number = |key: &str| self.state.get(key).and_then(AdapterValue::number);
        let title = non_empty("title")?;
        Some(AdapterSnapshot {
            bundle_identifier: string("bundleIdentifier"),
            title: Some(title),
            artist: non_empty("artist"),
            album: non_empty("album"),
            is_playing: self
                .state
                .get("playing")
                .and_then(AdapterValue::bool)
                .unwrap_or(false),
            duration: number("duration"),
            elapsed_time: number("elapsedTime"),
            timestamp: self
                .state
                .get("timestamp")
                .and_then(AdapterValue::string)
                .and_then(parse_iso8601),
            artwork_base64: string("artworkData"),
        })
    }
}

/// `ISO8601DateFormatter` with `.withInternetDateTime`, then with
/// `.withFractionalSeconds`: `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM|±HHMM)`.
/// Returns Unix seconds.
pub fn parse_iso8601(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = bytes.get(range)?;
        if part.is_empty() || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let separator = |index: usize, expected: u8| bytes.get(index) == Some(&expected);
    if !(separator(4, b'-')
        && separator(7, b'-')
        && separator(10, b'T')
        && separator(13, b':')
        && separator(16, b':'))
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut index = 19;
    let mut fraction = 0.0;
    if separator(index, b'.') {
        let start = index + 1;
        let mut end = start;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return None;
        }
        fraction = format!("0.{}", std::str::from_utf8(&bytes[start..end]).ok()?)
            .parse()
            .ok()?;
        index = end;
    }
    let offset_seconds = match bytes.get(index)? {
        b'Z' if index + 1 == bytes.len() => 0,
        sign @ (b'+' | b'-') => {
            let rest = &text[index + 1..];
            let (hours, minutes) = match rest.len() {
                5 if rest.as_bytes()[2] == b':' => {
                    (number(index + 1..index + 3)?, number(index + 4..index + 6)?)
                }
                4 => (number(index + 1..index + 3)?, number(index + 3..index + 5)?),
                _ => return None,
            };
            if hours > 23 || minutes > 59 {
                return None;
            }
            let magnitude = hours * 3600 + minutes * 60;
            if *sign == b'-' {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds as f64 + fraction)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

// MARK: - Phone side: routing remote commands

/// Where a playback command on the phone goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaRoute {
    Mac { id: String, command: MediaCommand },
    SetMuted { id: String, muted: bool },
    None,
}

/// Phone-side Now Playing state of every connected Mac plus the routing
/// decision.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaControlRouter {
    now_playing: BTreeMap<String, NowPlayingInfo>,
}

impl MediaControlRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// What each Mac reported, by source id.
    pub fn now_playing(&self) -> &BTreeMap<String, NowPlayingInfo> {
        &self.now_playing
    }

    pub fn now_playing_received(&mut self, id: &str, info: Option<NowPlayingInfo>) {
        match info {
            Some(info) => {
                self.now_playing.insert(id.to_owned(), info);
            }
            None => {
                self.now_playing.remove(id);
            }
        }
    }

    /// The control connection went away: what it reported is stale.
    pub fn forget(&mut self, id: &str) {
        self.now_playing.remove(id);
    }

    /// Whether `source` takes playback commands from the phone.
    pub fn can_control(&self, source: Option<&Source>) -> bool {
        let Some(source) = source else { return false };
        let Some(status) = source.status.as_ref() else {
            return false;
        };
        if !source.connected
            || status.protocol_version.unwrap_or(1) < ControlProtocol::MEDIA_VERSION
        {
            return false;
        }
        self.now_playing
            .get(&source.id)
            .is_some_and(|info| info.can_control)
    }

    /// `active`: the arbiter's active source (`None`: none).
    pub fn route(&self, command: MediaCommand, active: Option<&Source>) -> MediaRoute {
        let Some(active) = active else {
            return MediaRoute::None;
        };
        if self.can_control(Some(active)) {
            return MediaRoute::Mac {
                id: active.id.clone(),
                command,
            };
        }
        let Some(status) = active.status.as_ref() else {
            return MediaRoute::None;
        };
        let id = active.id.clone();
        match command {
            MediaCommand::Play => MediaRoute::SetMuted { id, muted: false },
            MediaCommand::Pause => MediaRoute::SetMuted { id, muted: true },
            MediaCommand::TogglePlayPause => MediaRoute::SetMuted {
                id,
                muted: !status.muted,
            },
            MediaCommand::NextTrack | MediaCommand::PreviousTrack => MediaRoute::None,
        }
    }
}
