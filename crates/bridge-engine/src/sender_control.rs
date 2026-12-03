//! The sender's control logic: port of the Swift Mac sender's
//! `SenderController+Remote.swift` (`handle`, `phoneConnect`,
//! `phoneRelease`, `remoteStateChanged`, `makeStatus`) and the streaming
//! decision of `SenderController.evaluate`, as a pure state machine.
//!
//! Inputs: control sessions opening and closing, their decoded messages,
//! the visible `_macaudiobridge._udp` receivers, and a monotonic clock.
//! Outputs: [`SenderCommand`]s for the runner (send a message, close a
//! session) and the state it reads back ([`SenderController::stream_target`],
//! [`SenderController::gain`], [`SenderController::encoding`]).
//!
//! Differences from the Mac app, all because a desktop sender captures a
//! device instead of owning a virtual output:
//! - Without an output port (`suite send`, a device picked by hand that is
//!   not the bridge) "output is ours" is always true while the sender
//!   runs, so streaming starts as soon as the receiver selection has a
//!   target, exactly like the Mac with "iPhone (Mac Audio Bridge)"
//!   selected; `disconnect` / `release` cannot restore a previous output,
//!   so they always pause (Swift `releasedHold`) until the next `connect`;
//!   volume and mute are a software gain (the Mac applies the virtual
//!   device's volume scalar the same way, `VolumeGate`).
//! - With an output port ([`SenderController::attach_output`], see
//!   `sender_output` and the `output` submodule) the bridge's volume and
//!   mute are the gain, and when it follows the default output, streaming
//!   needs the bridge to be the Mac's default output and `connect` /
//!   `release` switch the output, as on the Mac.
//! - Sends `claim` only after [`SenderController::resume_after_release`]
//!   or a receiver picked on this computer while a phone's release holds
//!   the stream ([`LocalCommand::SelectReceiver`]); no Mac-side output
//!   selection to report, see `sender_takeover`. `micState`, `micStart`
//!   and `micStop` are `sender_mic`'s (next to this controller). `nowPlaying` and
//!   `media` are not handled here but by `now_playing::MediaLink` next to
//!   this controller (macOS today; TODO Windows GSMTC, Linux MPRIS).
//! - Internet mode (see `sender_internet`): the runner decides the stream
//!   link (profile and path) from the address it streams to and hands it in
//!   with [`SenderController::set_link`]; the encoding and the status follow
//!   it, `setInternetQuality` picks the WAN rung.
//! - `audioPlaying` is reported only while streaming: between runs the
//!   capture is drained, not measured (the Mac asks Core Audio whether its
//!   virtual device is running).
//! - The "cannot see this iPhone's receiver" problem says "This computer"
//!   where the Mac says "The Mac".

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bridge_proto::control::{ControlMessage, PhoneHello, SourceStatus};
use bridge_proto::quality::{InternetQuality, StreamEncoding, StreamQuality};
use bridge_proto::quality::StreamProfileExt;
use bridge_proto::selection::{ReceiverSelection, ReceiverSelectionStatus, ReceiverTarget};
use bridge_proto::tailscale::TailscaleStatus;
use bridge_core::StreamProfile;

use crate::sender_internet::{InternetMode, StreamLink, TailscaleState};
use crate::sender_output::{OutputPort, DRIVER_MISSING};
use crate::sender_takeover::{streams_to, PendingClaim};

/// A control session (one TCP connection from a phone).
pub type SessionId = u64;

/// What the runner must do.
#[allow(clippy::large_enum_variant)] // Short-lived, one per message.
#[derive(Clone, Debug, PartialEq)]
pub enum SenderCommand {
    Send(SessionId, ControlMessage),
    Close(SessionId),
}

/// Live numbers the status reports, from the audio path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StreamReport {
    /// Audible samples went out within 1.5 s (status `audioPlaying`).
    pub audio_playing: bool,
    /// Wire bytes this streaming session (status `sessionBytes`).
    pub session_bytes: u64,
    /// ≈ MB per hour at the recent rate (status `megabytesPerHour`).
    pub megabytes_per_hour: f64,
}

/// A change made on this computer (the desktop app's menu), not by a
/// phone. Validated like the phone's commands; phones get the new status.
#[derive(Clone, Debug, PartialEq)]
pub enum LocalCommand {
    SetVolume(f32),
    SetMuted(bool),
    /// Ignored unless a LAN choice.
    SetQuality(StreamQuality),
    /// A receiver by service name (`None`: automatic).
    SelectReceiver(Option<String>),
    /// The Internet profile's Opus rung (the phone's `setInternetQuality`).
    SetInternetQuality(InternetQuality),
}

/// Fixed facts about this sender.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderIdentity {
    pub source_id: String,
    /// The advertised name (the one Bonjour actually registered).
    pub name: String,
    /// What the phone shows as "Output: …" (the capture source).
    pub output_device_name: Option<String>,
}

struct Session {
    peer: SocketAddr,
    hello: Option<PhoneHello>,
    last_sent: Option<(SourceStatus, f64)>,
}

pub struct SenderController {
    identity: SenderIdentity,
    source_tag: u32,
    sessions: BTreeMap<SessionId, Session>,
    selection: ReceiverSelection,
    released_hold: bool,
    used_by: Option<String>,
    volume: f32,
    muted: bool,
    quality: StreamQuality,
    internet_quality: InternetQuality,
    /// The target being streamed to (`None`: not streaming).
    active_target: Option<ReceiverTarget>,
    /// A problem to show on the phone (capture failed, …). Like Swift's
    /// `failureMessage` it does not stop streaming.
    problem: Option<String>,
    report: StreamReport,
    /// Tailnet book, Tailscale status and the stream link (3.6).
    internet: InternetMode,
    /// A `claim` waiting for the stream to start (3.5).
    claim: PendingClaim,
    /// The bridge output (`None`: no output to follow or volume to link).
    output: Option<OutputPort>,
}

#[path = "sender_control_output.rs"]
mod output;

impl SenderController {
    /// Swift `statusHeartbeat`.
    pub const STATUS_HEARTBEAT: f64 = 2.0;
    /// Audible within this many seconds = `audioPlaying` (Swift).
    pub const AUDIBLE_WINDOW: f64 = 1.5;

    pub fn new(identity: SenderIdentity, stored_receiver: Option<&str>, quality: StreamQuality, now: f64) -> Self {
        let source_tag = bridge_core::source_tag(&identity.source_id);
        let quality = if StreamQuality::LAN_CHOICES.contains(&quality) { quality } else { StreamQuality::default() };
        Self {
            identity,
            source_tag,
            sessions: BTreeMap::new(),
            selection: ReceiverSelection::new(stored_receiver, "", now),
            released_hold: false,
            used_by: None,
            volume: 1.0,
            muted: false,
            quality,
            internet_quality: InternetQuality::default(),
            active_target: None,
            problem: None,
            report: StreamReport::default(),
            internet: InternetMode::new(),
            claim: PendingClaim::default(),
            output: None,
        }
    }

    pub fn source_tag(&self) -> u32 {
        self.source_tag
    }

    pub fn identity(&self) -> &SenderIdentity {
        &self.identity
    }

    /// The registered Bonjour name changed (a rename on conflict).
    pub fn set_name(&mut self, name: String, now: f64) -> Vec<SenderCommand> {
        self.identity.name = name;
        self.remote_state_changed(true, now)
    }

    /// The target to stream to (`None`: stop).
    pub fn stream_target(&self) -> Option<&ReceiverTarget> {
        self.active_target.as_ref()
    }

    pub fn selection_status(&self) -> &ReceiverSelectionStatus {
        self.selection.status()
    }

    /// The receiver picked by service name: on this computer, at start, or
    /// by a phone's `connect` (Swift `selectedReceiver`, which the Mac app
    /// saves). `None`: automatic, or a chosen host (which clears the pick).
    /// A receiver picked only because it is the one visible is still
    /// automatic.
    pub fn selected_receiver(&self) -> Option<&str> {
        self.selection.stored_selection()
    }

    /// The host chosen on this computer ([`Self::choose_host`]; it wins
    /// over every receiver). A phone's `connect` or a receiver pick clears
    /// it.
    pub fn chosen_host(&self) -> Option<&str> {
        self.selection.stored_host()
    }

    /// The gain the audio path applies (Swift `VolumeGate`: 0 when muted).
    pub fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }

    pub fn quality(&self) -> StreamQuality {
        self.quality
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    /// What the audio path encodes: the LAN pick, or on the WAN profile the
    /// Internet quality's rung (Swift `applyEffectiveQuality`).
    pub fn encoding(&self) -> StreamEncoding {
        self.profile().encoding(self.quality, self.internet_quality)
    }

    /// The profile the audio path marks and paces for.
    pub fn profile(&self) -> StreamProfile {
        self.internet.link().profile
    }

    pub fn internet_quality(&self) -> InternetQuality {
        self.internet_quality
    }

    pub fn internet(&self) -> &InternetMode {
        &self.internet
    }

    /// The Internet quality a start begins with (a tray's saved pick); no
    /// status goes out, there are no sessions yet.
    pub fn set_initial_internet_quality(&mut self, quality: InternetQuality) {
        self.internet_quality = quality;
    }

    /// Seeds the tailnet address book saved from an earlier run (Swift
    /// keeps `tailnetBook` in UserDefaults), so a saved receiver is
    /// reachable over the tailnet before its phone says hello again.
    pub fn seed_tailnet_book(&mut self, book: &std::collections::BTreeMap<String, Vec<String>>, now: f64) {
        if self.internet.seed_book(book) {
            self.selection.update_remote_reachable(self.internet.remote_receivers(), now);
        }
    }

    /// The tailnet addresses of the phone receiving on `service`.
    pub fn tailnet_addresses_for(&self, service: &str) -> &[String] {
        self.internet.tailnet_addresses(service)
    }

    /// The runner decided the stream's profile and path (Swift
    /// `updateProfile`).
    pub fn set_link(&mut self, link: StreamLink, now: f64) -> Vec<SenderCommand> {
        if !self.internet.set_link(link) {
            return Vec::new();
        }
        self.remote_state_changed(false, now)
    }

    /// A Tailscale poll (Swift `tailscaleUpdated`, own addresses as in
    /// `refreshInternetHousekeeping`).
    pub fn set_tailscale(
        &mut self,
        state: TailscaleState,
        status: Option<TailscaleStatus>,
        now: f64,
    ) -> Vec<SenderCommand> {
        let own_changed = self.internet.set_tailscale(state, status);
        self.remote_state_changed(own_changed, now)
    }

    /// Swift `resumeAfterRelease` ("Resume streaming" after another
    /// computer took the phone over): streams again and claims the phone.
    pub fn resume_after_release(&mut self, now: f64) -> Vec<SenderCommand> {
        self.released_hold = false;
        self.used_by = None;
        self.claim.arm(now);
        self.evaluate(now)
    }

    /// Swift `chooseHost`: stream to an address (a phone's tailnet IP) even
    /// while receivers are visible; `None` goes back to the receiver list.
    pub fn choose_host(&mut self, host: Option<&str>, now: f64) -> Vec<SenderCommand> {
        let host = host.map(str::trim).filter(|h| !h.is_empty());
        self.selection.select_host(host, now);
        self.evaluate(now)
    }

    /// Swift `forgetRemoteReceiver`.
    pub fn forget_remote_receiver(&mut self, service: &str, now: f64) -> Vec<SenderCommand> {
        if self.internet.forget(service) {
            self.selection.update_remote_reachable(self.internet.remote_receivers(), now);
        }
        self.evaluate(now)
    }

    /// Whether `released_hold` keeps the stream paused (a release by a
    /// phone, until its next `connect` or [`Self::resume_after_release`]).
    pub fn is_released(&self) -> bool {
        self.released_hold
    }

    pub fn used_by(&self) -> Option<&str> {
        self.used_by.as_deref()
    }

    /// The peer address of a session whose phone receives on `service`
    /// (proven reachable; carries the IPv6 scope id).
    pub fn peer_for_service(&self, service: &str) -> Option<SocketAddr> {
        self.sessions
            .values()
            .find(|s| s.hello.as_ref().is_some_and(|h| h.receiver_service == service))
            .map(|s| s.peer)
    }

    /// Phones with an open session that said hello (name per session).
    pub fn phones(&self) -> Vec<(SessionId, String)> {
        self.sessions.iter().filter_map(|(id, s)| s.hello.as_ref().map(|h| (*id, h.phone_name.clone()))).collect()
    }

    /// The hello of each open session that said one.
    pub fn hellos(&self) -> Vec<(SessionId, &PhoneHello)> {
        self.sessions.iter().filter_map(|(id, s)| s.hello.as_ref().map(|h| (*id, h))).collect()
    }

    /// Whether session `id` is open and said hello (its other messages
    /// are acted on only then, as in Swift `handle(_:from:)`).
    pub fn has_hello(&self, id: SessionId) -> bool {
        self.sessions.get(&id).is_some_and(|s| s.hello.is_some())
    }

    pub fn set_problem(&mut self, problem: Option<String>, now: f64) -> Vec<SenderCommand> {
        if self.problem == problem {
            return Vec::new();
        }
        self.problem = problem;
        self.evaluate(now)
    }

    pub fn set_report(&mut self, report: StreamReport) {
        self.report = report;
    }

    /// Sets the volume from the command line before any phone connects.
    /// Ignored with an output port: the bridge's own volume wins.
    pub fn set_local_volume(&mut self, volume: f32) {
        if self.output.is_none() {
            self.volume = volume.clamp(0.0, 1.0);
        }
    }

    // MARK: - Inputs

    pub fn session_opened(&mut self, id: SessionId, peer: SocketAddr) {
        self.sessions.insert(id, Session { peer, hello: None, last_sent: None });
    }

    pub fn session_closed(&mut self, id: SessionId, now: f64) -> Vec<SenderCommand> {
        self.sessions.remove(&id);
        self.remote_state_changed(false, now)
    }

    /// The visible `_macaudiobridge._udp` receivers changed.
    pub fn receivers_changed(&mut self, names: &[String], now: f64) -> Vec<SenderCommand> {
        self.selection.update_visible_services(names.iter().cloned(), now);
        self.evaluate(now)
    }

    /// The menu pick of the Mac app: a receiver by name (`None`:
    /// automatic).
    pub fn select_receiver(&mut self, name: Option<&str>, now: f64) -> Vec<SenderCommand> {
        self.selection.select(name.filter(|n| !n.is_empty()), now);
        self.evaluate(now)
    }

    /// The ~1 Hz pass: selection grace timers, then status on change or
    /// every 2 s (Swift `refreshStats` → `evaluate`).
    pub fn tick(&mut self, now: f64) -> Vec<SenderCommand> {
        self.evaluate(now)
    }

    /// A decoded message from session `id` (Swift `handle(_:from:)`).
    pub fn handle(&mut self, id: SessionId, message: ControlMessage, now: f64) -> Vec<SenderCommand> {
        if let ControlMessage::Hello(hello) = message {
            let mut commands = Vec::new();
            // A phone that reconnected: its old session is stale.
            let stale: Vec<SessionId> = self
                .sessions
                .iter()
                .filter(|(other, s)| **other != id && s.hello.as_ref().is_some_and(|h| h.phone_id == hello.phone_id))
                .map(|(other, _)| *other)
                .collect();
            for other in stale {
                self.sessions.remove(&other);
                commands.push(SenderCommand::Close(other));
            }
            let Some(session) = self.sessions.get_mut(&id) else { return commands };
            if self.internet.record_hello(&hello) {
                self.selection.update_remote_reachable(self.internet.remote_receivers(), now);
            }
            session.hello = Some(hello);
            session.last_sent = None;
            commands.extend(self.remote_state_changed(true, now));
            return commands;
        }
        let Some(hello) = self.sessions.get(&id).and_then(|s| s.hello.clone()) else { return Vec::new() };
        match message {
            ControlMessage::Connect => self.phone_connect(&hello, now),
            ControlMessage::Disconnect => self.phone_release(&hello, None, now),
            ControlMessage::Release { by_name } => self.phone_release(&hello, Some(by_name), now),
            ControlMessage::SetVolume(volume) => {
                self.apply_volume(volume);
                self.remote_state_changed(false, now)
            }
            ControlMessage::SetMuted(muted) => {
                self.apply_muted(muted);
                self.remote_state_changed(false, now)
            }
            ControlMessage::SetQuality(quality) => {
                if quality == self.quality || !StreamQuality::LAN_CHOICES.contains(&quality) {
                    return Vec::new();
                }
                self.quality = quality;
                self.remote_state_changed(false, now)
            }
            ControlMessage::SetInternetQuality(quality) => {
                if quality == self.internet_quality {
                    return Vec::new();
                }
                self.internet_quality = quality;
                self.remote_state_changed(false, now)
            }
            // Carried out by `now_playing::MediaLink` (the runner).
            ControlMessage::Media(_) => Vec::new(),
            // Carried out by `sender_mic::MicRunner` (the runner).
            ControlMessage::MicState(_) => Vec::new(),
            ControlMessage::Hello(_)
            | ControlMessage::Status(_)
            | ControlMessage::Claim
            | ControlMessage::NowPlaying(_)
            | ControlMessage::MicStart
            | ControlMessage::MicStop => Vec::new(),
        }
    }

    /// A change from this computer's UI ([`LocalCommand`]).
    pub fn local(&mut self, command: LocalCommand, now: f64) -> Vec<SenderCommand> {
        match command {
            LocalCommand::SetVolume(volume) => {
                self.apply_volume(volume);
                self.remote_state_changed(false, now)
            }
            LocalCommand::SetMuted(muted) => {
                self.apply_muted(muted);
                self.remote_state_changed(false, now)
            }
            LocalCommand::SetQuality(quality) => {
                if quality == self.quality || !StreamQuality::LAN_CHOICES.contains(&quality) {
                    return Vec::new();
                }
                self.quality = quality;
                self.remote_state_changed(false, now)
            }
            LocalCommand::SelectReceiver(name) => {
                // Picking a receiver resumes a stream a phone paused (Swift
                // menu "Resume streaming", `resumeAfterRelease`: it claims
                // the phone back); "automatic" leaves the pause to the
                // phones.
                if name.as_deref().is_some_and(|n| !n.is_empty()) {
                    if self.released_hold {
                        self.claim.arm(now);
                    }
                    self.released_hold = false;
                    self.used_by = None;
                }
                self.select_receiver(name.as_deref(), now)
            }
            LocalCommand::SetInternetQuality(quality) => {
                if quality == self.internet_quality {
                    return Vec::new();
                }
                self.internet_quality = quality;
                self.remote_state_changed(false, now)
            }
        }
    }

    // MARK: - Commands (Swift phoneConnect / phoneRelease)

    fn phone_connect(&mut self, hello: &PhoneHello, now: f64) -> Vec<SenderCommand> {
        self.used_by = None;
        self.released_hold = false;
        self.claim.clear();
        self.selection.select(Some(&hello.receiver_service), now);
        self.connect_output(now);
        self.evaluate(now)
    }

    fn phone_release(&mut self, hello: &PhoneHello, by_name: Option<String>, now: f64) -> Vec<SenderCommand> {
        let phone_target = ReceiverTarget::Service(hello.receiver_service.clone());
        // A phone we are not streaming to cannot stop our stream elsewhere.
        if self.active_target.as_ref() != Some(&phone_target)
            && self.selection.target() != Some(&phone_target)
            && !self.is_streaming_to(hello)
        {
            return self.remote_state_changed(true, now);
        }
        self.used_by = by_name;
        self.claim.clear();
        // Switch the output back; with nothing to restore (no output that
        // follows, or nowhere to go) pause until the next connect.
        if self.release_output(now) {
            self.released_hold = true;
        }
        self.evaluate(now)
    }

    // MARK: - Evaluation

    /// Swift `evaluate`: the streaming decision, then the status reports.
    fn evaluate(&mut self, now: f64) -> Vec<SenderCommand> {
        self.selection.tick(now);
        self.observe_output(now);
        let target = if self.released_hold || !self.output_allows_streaming() {
            None
        } else {
            self.selection.target().cloned()
        };
        if self.active_target.is_none() && target.is_some() {
            // A new run: the previous run's data usage is not this one's
            // (Swift resets the meter before the first status of a run).
            self.report = StreamReport::default();
        }
        self.active_target = target;
        self.remote_state_changed(false, now)
    }

    /// Whether the stream goes to `hello`'s receiver (Swift `isStreaming(to:)`).
    pub fn is_streaming_to(&self, hello: &PhoneHello) -> bool {
        streams_to(self.active_target.as_ref(), hello, |host| self.internet.addresses_for_host(host))
    }

    /// Swift `remoteStateChanged(force:)`: the pending claim first, then
    /// each phone's status when it changed, or every
    /// [`Self::STATUS_HEARTBEAT`] seconds.
    fn remote_state_changed(&mut self, force: bool, now: f64) -> Vec<SenderCommand> {
        let sessions = self.sessions.iter().filter_map(|(id, s)| s.hello.as_ref().map(|h| (*id, h)));
        let internet = &self.internet;
        let mut commands: Vec<SenderCommand> = self
            .claim
            .take_due(now, self.active_target.as_ref(), sessions, |host| internet.addresses_for_host(host))
            .into_iter()
            .map(|id| SenderCommand::Send(id, ControlMessage::Claim))
            .collect();
        let ids: Vec<SessionId> = self.sessions.keys().copied().collect();
        for id in ids {
            let Some(hello) = self.sessions[&id].hello.clone() else { continue };
            let status = self.make_status(&hello);
            let session = self.sessions.get_mut(&id).expect("listed above");
            if !force {
                if let Some((last, at)) = &session.last_sent {
                    if *last == status && now - at < Self::STATUS_HEARTBEAT {
                        continue;
                    }
                }
            }
            session.last_sent = Some((status.clone(), now));
            commands.push(SenderCommand::Send(id, ControlMessage::Status(status)));
        }
        commands
    }

    /// Swift `makeStatus(for:)`.
    pub fn make_status(&self, hello: &PhoneHello) -> SourceStatus {
        let streaming_to_phone = self.is_streaming_to(hello);
        let streaming = self.active_target.is_some();
        SourceStatus {
            source_id: self.identity.source_id.clone(),
            name: self.identity.name.clone(),
            source_tag: self.source_tag,
            driver_installed: self.output.as_ref().map_or(true, OutputPort::driver_installed),
            output_is_ours: self.output.as_ref().map_or(true, |o| !o.follows_default() || o.output_is_ours()),
            streaming_to_you: streaming_to_phone,
            streaming_to: self.active_target.as_ref().map(|t| t.display_name().to_owned()),
            audio_playing: streaming && self.report.audio_playing,
            output_device_name: self.output_device_name(),
            volume: (self.volume * 100.0).round() / 100.0,
            muted: self.muted,
            quality: self.quality,
            used_by: self.used_by.clone(),
            problem: self.problem_for(hello),
            tailnet_addresses: Some(self.internet.own_tailnet_addresses().to_vec()).filter(|a| !a.is_empty()),
            path: streaming_to_phone.then_some(self.internet.link().path),
            profile: streaming_to_phone.then_some(self.profile()),
            quality_note: if streaming_to_phone {
                self.profile().quality_note(self.quality, self.internet_quality)
            } else {
                None
            },
            session_bytes: streaming_to_phone.then_some(self.report.session_bytes as i64),
            megabytes_per_hour: streaming_to_phone.then_some((self.report.megabytes_per_hour * 10.0).round() / 10.0),
            internet_quality: Some(self.internet_quality),
            ..SourceStatus::default()
        }
    }

    /// Swift `problem(for:)`, minus the Local Network case (and the driver
    /// case without an output port that follows the default output).
    fn problem_for(&self, hello: &PhoneHello) -> Option<String> {
        if self.output.as_ref().is_some_and(|o| o.follows_default() && !o.driver_installed()) {
            return Some(DRIVER_MISSING.to_owned());
        }
        if let Some(problem) = &self.problem {
            return Some(problem.clone());
        }
        if let Some(problem) = self.output.as_ref().and_then(OutputPort::problem) {
            return Some(problem.to_owned());
        }
        if !self.released_hold && self.output_allows_streaming() && self.active_target.is_none() {
            if let ReceiverSelectionStatus::Looking(name) = self.selection.status() {
                if *name == hello.receiver_service {
                    return Some("This computer cannot see this iPhone's receiver yet".to_owned());
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_proto::quality::StreamPath;
    use std::net::{Ipv4Addr, SocketAddrV4};

    fn controller() -> SenderController {
        SenderController::new(
            SenderIdentity {
                source_id: "SRC-1".into(),
                name: "Desk".into(),
                output_device_name: Some("Test tone".into()),
            },
            None,
            StreamQuality::Opus96,
            0.0,
        )
    }

    fn peer() -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 50_000))
    }

    fn statuses(commands: &[SenderCommand]) -> Vec<(SessionId, SourceStatus)> {
        commands
            .iter()
            .filter_map(|c| match c {
                SenderCommand::Send(id, ControlMessage::Status(s)) => Some((*id, s.clone())),
                _ => None,
            })
            .collect()
    }

    fn hello(phone: &str, service: &str) -> ControlMessage {
        ControlMessage::Hello(PhoneHello::new(phone, format!("{phone} name"), service))
    }

    #[test]
    fn hello_gets_a_status_at_once_and_connect_streams_to_that_receiver() {
        let mut c = controller();
        c.session_opened(1, peer());
        let s = statuses(&c.handle(1, hello("P1", "iPhone ABCD"), 0.0));
        assert_eq!(s.len(), 1);
        let status = &s[0].1;
        assert_eq!(status.source_tag, bridge_core::source_tag("SRC-1"));
        assert_eq!(status.protocol_version, Some(6));
        assert!(!status.streaming_to_you);
        assert_eq!(status.quality, StreamQuality::Opus96);
        // Connect before the receiver is visible: looking, with a problem.
        let s = statuses(&c.handle(1, ControlMessage::Connect, 0.1));
        assert_eq!(s[0].1.problem.as_deref(), Some("This computer cannot see this iPhone's receiver yet"));
        assert_eq!(c.stream_target(), None);
        let s = statuses(&c.receivers_changed(&["iPhone ABCD".into(), "Other 1234".into()], 0.2));
        assert!(s[0].1.streaming_to_you);
        assert_eq!(s[0].1.path, Some(StreamPath::Local));
        assert_eq!(s[0].1.profile, Some(StreamProfile::Lan));
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone ABCD".into())));
        assert_eq!(c.peer_for_service("iPhone ABCD"), Some(peer()));
    }

    #[test]
    fn a_single_visible_receiver_is_streamed_to_automatically() {
        let mut c = controller();
        c.receivers_changed(&["iPhone ABCD".into()], 0.0);
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone ABCD".into())));
    }

    /// What a tray saves as its "Stream to" pick: a phone's `connect`
    /// counts, a receiver used only because it is the one visible does not.
    #[test]
    fn the_selected_receiver_is_the_pick_a_phone_or_this_computer_made() {
        let mut c = controller();
        c.receivers_changed(&["iPhone A".into()], 0.0);
        assert!(c.stream_target().is_some());
        assert_eq!(c.selected_receiver(), None, "the only one visible: automatic");
        c.receivers_changed(&["iPhone A".into(), "iPhone B".into()], 0.1);
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone B"), 0.2);
        assert_eq!(c.selected_receiver(), None, "a hello picks nothing");
        c.handle(1, ControlMessage::Connect, 0.3);
        assert_eq!(c.selected_receiver(), Some("iPhone B"));
        // A release pauses; the pick stays.
        c.handle(1, ControlMessage::Disconnect, 0.4);
        assert_eq!(c.selected_receiver(), Some("iPhone B"));
        c.local(LocalCommand::SelectReceiver(Some("iPhone A".into())), 0.5);
        assert_eq!(c.selected_receiver(), Some("iPhone A"));
        // A chosen host clears the pick; a phone's connect clears the host.
        c.choose_host(Some("192.0.2.10"), 0.6);
        assert_eq!(c.selected_receiver(), None);
        assert_eq!(c.chosen_host(), Some("192.0.2.10"));
        c.handle(1, ControlMessage::Connect, 0.7);
        assert_eq!(c.selected_receiver(), Some("iPhone B"));
        assert_eq!(c.chosen_host(), None);
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone B".into())));
        c.local(LocalCommand::SelectReceiver(None), 0.8);
        assert_eq!(c.selected_receiver(), None);
        // A pick given at start.
        let stored = SenderController::new(c.identity().clone(), Some("iPhone A"), StreamQuality::Opus96, 0.0);
        assert_eq!(stored.selected_receiver(), Some("iPhone A"));
    }

    /// A phone whose hello names no receiver: its `connect` goes back to
    /// automatic and drops a chosen host, as Swift's `selectReceiver("")`;
    /// the empty name is never a pick.
    #[test]
    fn a_connect_without_a_receiver_name_is_automatic_never_an_empty_pick() {
        let mut c = controller();
        c.receivers_changed(&["iPhone A".into(), "iPhone B".into()], 0.0);
        c.local(LocalCommand::SelectReceiver(Some("iPhone A".into())), 0.1);
        c.session_opened(1, peer());
        c.handle(1, hello("P1", ""), 0.2);
        c.handle(1, ControlMessage::Connect, 0.3);
        assert_eq!((c.selected_receiver(), c.chosen_host()), (None, None));
        c.choose_host(Some("192.0.2.10"), 0.4);
        c.handle(1, ControlMessage::Connect, 0.5);
        assert_eq!((c.selected_receiver(), c.chosen_host()), (None, None));
    }

    #[test]
    fn disconnect_pauses_until_the_next_connect_and_only_the_streamed_phone_can_stop() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.session_opened(2, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        c.handle(2, hello("P2", "iPhone B"), 0.0);
        c.receivers_changed(&["iPhone A".into(), "iPhone B".into()], 0.0);
        c.handle(1, ControlMessage::Connect, 0.1);
        assert!(c.stream_target().is_some());
        // Phone B is not streamed to: its release changes nothing.
        let s = statuses(&c.handle(2, ControlMessage::Release { by_name: "Other Mac".into() }, 0.2));
        assert_eq!(s.len(), 2, "forced status to everyone");
        assert!(c.stream_target().is_some());
        let s = statuses(&c.handle(1, ControlMessage::Release { by_name: "Other Mac".into() }, 0.3));
        assert_eq!(c.stream_target(), None);
        let to_a = s.iter().find(|(id, _)| *id == 1).unwrap();
        assert_eq!(to_a.1.used_by.as_deref(), Some("Other Mac"));
        assert!(!to_a.1.streaming_to_you);
        // Still paused on later passes.
        c.tick(5.0);
        assert_eq!(c.stream_target(), None);
        c.handle(1, ControlMessage::Connect, 6.0);
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone A".into())));
    }

    #[test]
    fn volume_mute_and_quality_follow_the_phone() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        let s = statuses(&c.handle(1, ControlMessage::SetVolume(0.333), 0.1));
        assert_eq!(s[0].1.volume, 0.33);
        assert!((c.gain() - 0.333).abs() < 1e-6);
        c.handle(1, ControlMessage::SetMuted(true), 0.2);
        assert_eq!(c.gain(), 0.0);
        let s = statuses(&c.handle(1, ControlMessage::SetQuality(StreamQuality::Pcm), 0.3));
        assert_eq!(s[0].1.quality, StreamQuality::Pcm);
        assert_eq!(c.encoding(), StreamEncoding::lan(StreamQuality::Pcm));
        // Same quality again: nothing to send.
        assert!(c.handle(1, ControlMessage::SetQuality(StreamQuality::Pcm), 0.4).is_empty());
        // Internet qualities are not LAN choices.
        let wan_only = StreamQuality::ALL
            .into_iter()
            .find(|q| !StreamQuality::LAN_CHOICES.contains(q))
            .expect("a quality outside the LAN choices");
        assert!(c.handle(1, ControlMessage::SetQuality(wan_only), 0.5).is_empty());
        assert_eq!(c.quality(), StreamQuality::Pcm);
        let s = statuses(&c.handle(1, ControlMessage::SetInternetQuality(InternetQuality::Saver), 0.6));
        assert_eq!(s[0].1.internet_quality, Some(InternetQuality::Saver));
    }

    /// The live sequence: mute, the phone's control session drops and a
    /// new one says hello, then unmute. The new session must learn the
    /// mute at once (its status is not de-duplicated against the old
    /// session) and the unmute must restore the gain and be reported.
    #[test]
    fn unmute_after_the_phone_reconnects_restores_the_gain_and_is_reported() {
        let mut c = controller();
        c.session_opened(3, peer());
        c.handle(3, hello("P1", "iPhone A"), 0.0);
        c.receivers_changed(&["iPhone A".into()], 0.0);
        c.handle(3, ControlMessage::Connect, 0.1);
        c.handle(3, ControlMessage::SetVolume(0.8), 0.2);
        let s = statuses(&c.handle(3, ControlMessage::SetMuted(true), 0.3));
        assert!(s[0].1.muted);
        assert_eq!(c.gain(), 0.0);
        // The session drops and comes back; the stream keeps going.
        c.session_closed(3, 1.0);
        c.session_opened(4, peer());
        assert!(!c.has_hello(4));
        let s = statuses(&c.handle(4, hello("P1", "iPhone A"), 1.2));
        assert_eq!(s.len(), 1, "the new session gets its status at once");
        assert!(s[0].1.muted, "and it says muted");
        assert!(s[0].1.streaming_to_you);
        assert!(c.has_hello(4));
        let s = statuses(&c.handle(4, ControlMessage::SetMuted(false), 1.3));
        assert_eq!(s.len(), 1);
        assert!(!s[0].1.muted);
        assert_eq!(s[0].1.volume, 0.8);
        assert!((c.gain() - 0.8).abs() < 1e-6);
        // Heartbeats keep saying unmuted.
        let s = statuses(&c.tick(4.0));
        assert!(!s[0].1.muted);
        assert!((c.gain() - 0.8).abs() < 1e-6);
    }

    #[test]
    fn status_goes_out_on_change_or_every_two_seconds() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        assert!(statuses(&c.tick(1.0)).is_empty());
        assert_eq!(statuses(&c.tick(2.0)).len(), 1);
        assert!(statuses(&c.tick(3.0)).is_empty());
        c.set_report(StreamReport { audio_playing: true, ..Default::default() });
        // Not streaming: audioPlaying stays false, so nothing changed.
        assert!(statuses(&c.tick(3.1)).is_empty());
    }

    #[test]
    fn a_reconnected_phone_closes_its_stale_session() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        c.session_opened(2, peer());
        let commands = c.handle(2, hello("P1", "iPhone A"), 1.0);
        assert!(commands.contains(&SenderCommand::Close(1)));
        assert_eq!(c.phones().len(), 1);
    }

    #[test]
    fn messages_before_hello_are_ignored() {
        let mut c = controller();
        c.session_opened(1, peer());
        assert!(c.handle(1, ControlMessage::Connect, 0.0).is_empty());
        assert!(c.handle(1, ControlMessage::SetVolume(0.1), 0.0).is_empty());
        assert_eq!(c.volume(), 1.0);
    }

    #[test]
    fn a_problem_is_reported_and_streaming_goes_on() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        c.receivers_changed(&["iPhone A".into()], 0.0);
        assert!(c.stream_target().is_some());
        let s = statuses(&c.set_problem(Some("Capture failed".into()), 1.0));
        assert_eq!(s[0].1.problem.as_deref(), Some("Capture failed"));
        assert!(s[0].1.streaming_to_you, "a problem does not stop the stream (Swift failureMessage)");
        let s = statuses(&c.set_problem(None, 2.0));
        assert_eq!(s[0].1.problem, None);
    }

    #[test]
    fn a_new_run_does_not_report_the_previous_runs_data_rate() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone A"), 0.0);
        c.receivers_changed(&["iPhone A".into()], 0.0);
        c.set_report(StreamReport { audio_playing: true, session_bytes: 5_000_000, megabytes_per_hour: 340.0 });
        c.handle(1, ControlMessage::Disconnect, 1.0);
        let s = statuses(&c.handle(1, ControlMessage::Connect, 2.0));
        assert!(s[0].1.streaming_to_you);
        assert_eq!(s[0].1.megabytes_per_hour, Some(0.0));
        assert_eq!(s[0].1.session_bytes, Some(0));
        assert!(!s[0].1.audio_playing);
    }

    #[test]
    fn local_commands_change_gain_quality_and_target_and_tell_the_phones() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone ABCD"), 0.0);
        let s = statuses(&c.local(LocalCommand::SetVolume(1.5), 1.0));
        assert_eq!(c.volume(), 1.0, "clamped");
        assert!(s.is_empty(), "no change, no status");
        let s = statuses(&c.local(LocalCommand::SetVolume(0.25), 2.0));
        assert_eq!((c.volume(), c.gain()), (0.25, 0.25));
        assert_eq!(s.len(), 1, "the phone hears about the change");
        c.local(LocalCommand::SetMuted(true), 3.0);
        assert_eq!(c.gain(), 0.0);
        c.local(LocalCommand::SetQuality(StreamQuality::Pcm), 4.0);
        assert_eq!(c.quality(), StreamQuality::Pcm);
        assert!(c.local(LocalCommand::SetQuality(StreamQuality::Opus64), 5.0).is_empty(), "not a LAN choice");
        assert_eq!(c.quality(), StreamQuality::Pcm);
        c.receivers_changed(&["iPhone ABCD".to_owned()], 6.0);
        c.local(LocalCommand::SelectReceiver(Some("iPhone ABCD".into())), 6.0);
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone ABCD".into())));
    }

    #[test]
    fn a_local_internet_quality_pick_tells_the_phones_once() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone ABCD"), 0.0);
        let s = statuses(&c.local(LocalCommand::SetInternetQuality(InternetQuality::Saver), 1.0));
        assert_eq!(c.internet_quality(), InternetQuality::Saver);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1.internet_quality, Some(InternetQuality::Saver));
        assert!(c.local(LocalCommand::SetInternetQuality(InternetQuality::Saver), 2.0).is_empty(), "no change, no status");
        c.set_initial_internet_quality(InternetQuality::High);
        assert_eq!(c.internet_quality(), InternetQuality::High);
    }

    #[test]
    fn a_seeded_address_book_makes_a_saved_receiver_reachable() {
        let mut c = controller();
        let book = std::collections::BTreeMap::from([
            ("iPhone ABCD".to_owned(), vec!["100.64.0.20".to_owned(), "192.0.2.7".to_owned()]),
            ("   ".to_owned(), vec!["100.64.0.30".to_owned()]),
        ]);
        c.seed_tailnet_book(&book, 0.0);
        assert_eq!(c.tailnet_addresses_for("iPhone ABCD"), ["100.64.0.20".to_owned()], "only tailnet addresses");
        assert_eq!(c.internet().book().len(), 1, "a blank name is not kept");
    }

    #[test]
    fn a_local_receiver_pick_resumes_after_a_phone_disconnect() {
        let mut c = controller();
        c.session_opened(1, peer());
        c.handle(1, hello("P1", "iPhone ABCD"), 0.0);
        c.receivers_changed(&["iPhone ABCD".to_owned()], 0.0);
        c.handle(1, ControlMessage::Connect, 0.0);
        c.handle(1, ControlMessage::Disconnect, 1.0);
        assert_eq!(c.stream_target(), None, "paused by the phone");
        let commands = c.local(LocalCommand::SelectReceiver(None), 2.0);
        assert_eq!(c.stream_target(), None, "automatic keeps the phone's pause");
        assert!(!commands.contains(&SenderCommand::Send(1, ControlMessage::Claim)));
        let commands = c.local(LocalCommand::SelectReceiver(Some("iPhone ABCD".into())), 3.0);
        assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service("iPhone ABCD".into())));
        // Like Swift's resumeAfterRelease, the resume claims the phone back.
        assert!(commands.contains(&SenderCommand::Send(1, ControlMessage::Claim)), "{commands:?}");
    }
}
