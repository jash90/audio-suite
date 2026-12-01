//! Phone-side arbitration between Macs and the receiver's audio gate
//! (Swift `SourceArbiter.swift`).

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::source_tag;

use crate::control::{ControlMessage, SourceStatus};

/// Which audio sources the phone's receiver lets through (see [`SourceGate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceGateMode {
    /// Only this source tag.
    Locked(u32),
    /// Nothing is active: adopt the first stream whose tag is not excluded
    /// (sources the phone released or disconnected).
    AdoptAny { excluding: BTreeSet<u32> },
}

/// One Mac known to the arbiter (Swift `SourceArbiter.Source`).
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub tag: u32,
    /// Listed by the Bonjour browser.
    pub visible: bool,
    /// The control connection is up (hello sent).
    pub connected: bool,
    /// The latest status, None until one arrives (and after going offline).
    pub status: Option<SourceStatus>,
    /// A `release`/`disconnect` was sent and the source has not reported
    /// stopping yet (suppresses repeated releases).
    pub release_requested: bool,
    /// Reported streaming to us since it became active.
    pub streamed_since_activation: bool,
}

impl Source {
    fn new(id: &str, name: &str) -> Self {
        Source {
            id: id.to_owned(),
            name: name.to_owned(),
            tag: source_tag(id),
            visible: false,
            connected: false,
            status: None,
            release_requested: false,
            streamed_since_activation: false,
        }
    }

    pub fn is_online(&self) -> bool {
        self.visible || self.connected
    }

    pub fn is_streaming_to_us(&self) -> bool {
        self.status.as_ref().is_some_and(|status| status.streaming_to_you)
    }
}

/// A control message the app must send (Swift `SourceArbiter.Effect`).
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Send { to: String, message: ControlMessage },
}

impl Effect {
    pub fn send(to: &str, message: ControlMessage) -> Self {
        Effect::Send { to: to.to_owned(), message }
    }
}

/// Phone-side arbitration between Macs: the receiver plays exactly one
/// source. Pure state machine: the app feeds it Bonjour presence, control
/// connection state, the Macs' messages and user taps, and carries out the
/// returned [`Effect`]s (control messages) and [`Self::gate_mode`] (audio
/// filter).
///
/// Rules ("the newest explicit action wins", in the order events reach the
/// phone):
/// - `user_connect(A)`: A becomes active and is sent `connect`; the previous
///   active source and every other source reporting it streams to this
///   phone are sent `release(by_name: A)`.
/// - `claim_received(B)`: the same, without `connect` (B already streams).
/// - `user_disconnect(A)`: nothing active, A is sent `disconnect`.
/// - A status saying a source streams to us while another one is active (or
///   it was released) gets that source a `release`, once per streaming run.
/// - A status saying a source streams to us while nothing is active adopts
///   it.
/// - The active source stopping on its own or going offline leaves nothing
///   active; the last used source is kept for one-tap `reconnect_last`.
/// - Audio from a tag the gate adopted (`audio_adopted`) makes that source
///   active when its status does not contradict it; an unknown tag is kept
///   locked until `audio_stopped`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SourceArbiter {
    sources: BTreeMap<String, Source>,
    active_id: Option<String>,
    last_used_id: Option<String>,
    adopted_unknown_tag: Option<u32>,
    excluded_tags: BTreeSet<u32>,
}

impl SourceArbiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// `last_used`: the persisted last used source `(id, name)`, listed
    /// (offline) so it can be offered for reconnect before it is discovered.
    pub fn with_last_used(last_used: Option<(&str, &str)>) -> Self {
        let mut arbiter = Self::default();
        if let Some((id, name)) = last_used {
            arbiter.sources.insert(id.to_owned(), Source::new(id, name));
            arbiter.last_used_id = Some(id.to_owned());
        }
        arbiter
    }

    pub fn sources(&self) -> &BTreeMap<String, Source> {
        &self.sources
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn last_used_id(&self) -> Option<&str> {
        self.last_used_id.as_deref()
    }

    /// A stream the gate adopted whose tag matches no known source.
    pub fn adopted_unknown_tag(&self) -> Option<u32> {
        self.adopted_unknown_tag
    }

    /// Tags of sources the phone released or disconnected; not adopted again
    /// until claimed or connected.
    pub fn excluded_tags(&self) -> &BTreeSet<u32> {
        &self.excluded_tags
    }

    pub fn active(&self) -> Option<&Source> {
        self.active_id.as_ref().and_then(|id| self.sources.get(id))
    }

    pub fn last_used(&self) -> Option<&Source> {
        self.last_used_id.as_ref().and_then(|id| self.sources.get(id))
    }

    /// Sources for the list: online ones plus the last used, by name.
    pub fn listed(&self) -> Vec<&Source> {
        let mut list: Vec<&Source> = self
            .sources
            .values()
            .filter(|source| {
                source.is_online()
                    || Some(&source.id) == self.last_used_id.as_ref()
                    || Some(&source.id) == self.active_id.as_ref()
            })
            .collect();
        list.sort_by(|lhs, rhs| (lhs.name.to_lowercase(), &lhs.id).cmp(&(rhs.name.to_lowercase(), &rhs.id)));
        list
    }

    /// What the receiver's audio gate must let through.
    pub fn gate_mode(&self) -> SourceGateMode {
        if let Some(active) = self.active() {
            return SourceGateMode::Locked(active.tag);
        }
        if let Some(tag) = self.adopted_unknown_tag {
            return SourceGateMode::Locked(tag);
        }
        SourceGateMode::AdoptAny { excluding: self.excluded_tags.clone() }
    }

    // MARK: - Presence

    pub fn source_seen(&mut self, id: &str, name: &str) {
        let source = self.sources.entry(id.to_owned()).or_insert_with(|| Source::new(id, name));
        source.visible = true;
        if source.status.is_none() {
            source.name = name.to_owned();
        }
    }

    /// A source reached by address (tailnet / typed in), not browsed: listed
    /// without being marked visible; online once its control connection is
    /// up.
    pub fn source_known(&mut self, id: &str, name: &str) {
        self.sources.entry(id.to_owned()).or_insert_with(|| Source::new(id, name));
    }

    pub fn source_vanished(&mut self, id: &str) {
        if let Some(source) = self.sources.get_mut(id) {
            source.visible = false;
        }
        self.refresh_presence(id);
    }

    pub fn control_connected(&mut self, id: &str) {
        if let Some(source) = self.sources.get_mut(id) {
            source.connected = true;
            // A new connection: the previous release request may have been lost.
            source.release_requested = false;
        }
    }

    pub fn control_disconnected(&mut self, id: &str) {
        if let Some(source) = self.sources.get_mut(id) {
            source.connected = false;
        }
        self.refresh_presence(id);
    }

    /// Offline (neither browsed nor connected): forget its status, end it as
    /// the active source, drop it unless it is the last used one.
    fn refresh_presence(&mut self, id: &str) {
        let Some(source) = self.sources.get_mut(id) else { return };
        if source.is_online() {
            return;
        }
        source.status = None;
        source.release_requested = false;
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        if self.last_used_id.as_deref() != Some(id) {
            self.sources.remove(id);
        }
    }

    // MARK: - Messages from Macs

    pub fn status_received(&mut self, id: &str, status: SourceStatus) -> Vec<Effect> {
        let Some(source) = self.sources.get_mut(id) else { return Vec::new() };
        source.name = status.name.clone();
        source.tag = status.source_tag;
        let streaming = status.streaming_to_you;
        source.status = Some(status);
        let tag = source.tag;
        let streamed_since_activation = source.streamed_since_activation;
        let release_requested = source.release_requested;
        let is_active = self.active_id.as_deref() == Some(id);

        if !streaming {
            if let Some(source) = self.sources.get_mut(id) {
                source.release_requested = false;
            }
            if is_active && streamed_since_activation {
                // Stopped on the Mac side (output switched away).
                self.active_id = None;
            }
            return Vec::new();
        }
        if is_active {
            if let Some(source) = self.sources.get_mut(id) {
                source.streamed_since_activation = true;
            }
            return Vec::new();
        }
        if self.active_id.is_none() && !self.excluded_tags.contains(&tag) {
            // Already streaming when we learnt about it: adopt.
            let effects = self.activate(id, false);
            if let Some(source) = self.sources.get_mut(id) {
                source.streamed_since_activation = true;
            }
            return effects;
        }
        // Someone else is active, or we released this one: ask it (once per
        // streaming run) to stop.
        if release_requested {
            return Vec::new();
        }
        if let Some(source) = self.sources.get_mut(id) {
            source.release_requested = true;
        }
        let message = match self.active() {
            Some(active) => ControlMessage::Release { by_name: active.name.clone() },
            None => ControlMessage::Disconnect,
        };
        vec![Effect::send(id, message)]
    }

    pub fn claim_received(&mut self, id: &str) -> Vec<Effect> {
        if !self.sources.contains_key(id) {
            return Vec::new();
        }
        self.activate(id, false)
    }

    // MARK: - Audio gate

    /// The gate (in `AdoptAny`) let a new stream through.
    pub fn audio_adopted(&mut self, tag: u32) {
        if self.active_id.is_some() || self.excluded_tags.contains(&tag) {
            return;
        }
        // Swift picks an arbitrary dictionary entry; here the lowest id.
        let found = self.sources.values().find(|source| source.tag == tag).map(|source| {
            (source.id.clone(), source.status.as_ref().map(|status| status.streaming_to_you))
        });
        match found {
            Some((id, streaming)) => {
                // A stale datagram of a source that just reported stopping
                // must not make it active again.
                if streaming == Some(false) {
                    return;
                }
                self.activate_quietly(&id);
                if let Some(source) = self.sources.get_mut(&id) {
                    source.streamed_since_activation = streaming.is_some();
                }
            }
            None => self.adopted_unknown_tag = Some(tag),
        }
    }

    /// The adopted unknown stream went silent: open the gate again.
    pub fn audio_stopped(&mut self, tag: u32) {
        if self.adopted_unknown_tag == Some(tag) {
            self.adopted_unknown_tag = None;
        }
    }

    // MARK: - User actions

    /// Needs the control connection: `connect` must reach the Mac.
    pub fn user_connect(&mut self, id: &str) -> Vec<Effect> {
        match self.sources.get(id) {
            Some(source) if source.connected => self.activate(id, true),
            _ => Vec::new(),
        }
    }

    pub fn user_disconnect(&mut self, id: &str) -> Vec<Effect> {
        let Some(source) = self.sources.get_mut(id) else { return Vec::new() };
        source.release_requested = true;
        source.streamed_since_activation = false;
        let tag = source.tag;
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        self.excluded_tags.insert(tag);
        vec![Effect::send(id, ControlMessage::Disconnect)]
    }

    /// One-tap reconnect to the last used source, when it is connected.
    pub fn reconnect_last(&mut self) -> Vec<Effect> {
        match self.last_used_id.clone() {
            Some(id) => self.user_connect(&id),
            None => Vec::new(),
        }
    }

    // MARK: - Activation

    fn activate(&mut self, id: &str, send_connect: bool) -> Vec<Effect> {
        let previous = self.active_id.clone();
        let Some(name) = self.activate_quietly(id) else { return Vec::new() };
        let mut effects = Vec::new();
        // BTreeMap iterates by id, like Swift's `sorted(by: id)`.
        for other in self.sources.values_mut() {
            if other.id == id {
                continue;
            }
            let was_active = previous.as_deref() == Some(other.id.as_str());
            if !other.connected || !(was_active || other.is_streaming_to_us()) {
                continue;
            }
            effects.push(Effect::send(&other.id, ControlMessage::Release { by_name: name.clone() }));
            other.release_requested = true;
            other.streamed_since_activation = false;
            self.excluded_tags.insert(other.tag);
        }
        if send_connect {
            effects.push(Effect::send(id, ControlMessage::Connect));
        }
        effects
    }

    /// Makes `id` active and last used; returns its name.
    fn activate_quietly(&mut self, id: &str) -> Option<String> {
        let source = self.sources.get_mut(id)?;
        // Only a status received from now on counts: one in flight may
        // predate the action that made it active.
        source.streamed_since_activation = false;
        source.release_requested = false;
        let (tag, name) = (source.tag, source.name.clone());
        self.active_id = Some(id.to_owned());
        self.last_used_id = Some(id.to_owned());
        self.adopted_unknown_tag = None;
        self.excluded_tags.remove(&tag);
        Some(name)
    }
}

/// The receiver-side audio filter: decides, per datagram, whether it belongs
/// to the source being played. Switching to a new tag requires a datagram
/// carrying a primary frame, which the receiver then marks as a
/// discontinuity (the jitter buffer resets and the reader crossfades), so a
/// source switch never clicks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceGate {
    mode: SourceGateMode,
    /// Tag of the stream currently let through.
    current_tag: Option<u32>,
}

/// Verdict of [`SourceGate::admit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Drop,
    /// Let through. `new_stream`: the first datagram of a different stream
    /// (mark it a discontinuity, which resets the buffer). `adopted`: the
    /// gate picked the stream itself in `AdoptAny` (report it to the
    /// arbiter).
    Accept { new_stream: bool, adopted: bool },
}

impl Default for SourceGate {
    fn default() -> Self {
        Self::new(SourceGateMode::AdoptAny { excluding: BTreeSet::new() })
    }
}

impl SourceGate {
    pub fn new(mode: SourceGateMode) -> Self {
        SourceGate { mode, current_tag: None }
    }

    pub fn mode(&self) -> &SourceGateMode {
        &self.mode
    }

    pub fn current_tag(&self) -> Option<u32> {
        self.current_tag
    }

    pub fn set_mode(&mut self, mode: SourceGateMode) {
        self.mode = mode;
    }

    pub fn admit(&mut self, tag: u32, has_primary: bool) -> Admission {
        let is_new = self.current_tag != Some(tag);
        match &self.mode {
            SourceGateMode::Locked(allowed) => {
                if tag != *allowed || (is_new && !has_primary) {
                    return Admission::Drop;
                }
                self.current_tag = Some(tag);
                Admission::Accept { new_stream: is_new, adopted: false }
            }
            SourceGateMode::AdoptAny { excluding } => {
                if excluding.contains(&tag) || (is_new && !has_primary) {
                    return Admission::Drop;
                }
                // Lock onto the first stream; the arbiter confirms or reopens.
                self.mode = SourceGateMode::Locked(tag);
                self.current_tag = Some(tag);
                Admission::Accept { new_stream: is_new, adopted: true }
            }
        }
    }
}
