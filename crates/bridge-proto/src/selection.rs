//! Receiver selection, sender liveness and the receiver's Bonjour identity
//! (Swift `ReceiverSelection.swift` and the pure parts of
//! `ReceiverService.swift`). Time (`now`, seconds on a monotonic clock) is
//! passed in by the caller.

use unicode_segmentation::UnicodeSegmentation;
use std::collections::BTreeSet;

use crate::quality::DEFAULT_LIVENESS_TIMEOUT;
use crate::trust::trim_whitespaces;

/// Where the sender streams to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReceiverTarget {
    /// A Bonjour receiver by service name; the system resolves (and on a
    /// new connection re-resolves) its current address.
    Service(String),
    /// A typed-in host, port [`ReceiverService::PREFERRED_PORT`].
    Host(String),
}

impl ReceiverTarget {
    /// Service name or host, for menus and stats.
    pub fn display_name(&self) -> &str {
        match self {
            ReceiverTarget::Service(name) => name,
            ReceiverTarget::Host(host) => host,
        }
    }
}

/// Status of a [`ReceiverSelection`] for the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiverSelectionStatus {
    /// Nothing visible and no manual host.
    NoReceiver,
    /// Several receivers visible, none selected.
    ChooseReceiver { count: usize },
    /// The stored selection is not visible (yet / any more).
    Looking(String),
    /// Streaming target chosen; `automatic` when picked as the only visible
    /// receiver.
    Target { target: ReceiverTarget, automatic: bool },
}

/// Pure receiver-selection state machine for the sender. Inputs: the live
/// Bonjour browse results, the persisted selection, the manual host and a
/// monotonic clock. Output: `target` (None = nothing to stream to) and
/// `status` for the menu.
///
/// Precedence: an explicitly chosen host wins; then a stored selection
/// (while it is not visible the status is `Looking`, never a fallback to
/// something else); with no stored selection, a single visible receiver is
/// picked automatically (and stays picked while visible, even if more
/// appear); the manual host is used only when no service is selected that
/// way.
///
/// Internet mode: a receiver whose tailnet addresses are known
/// (`remote_reachable`) stays a valid target while Bonjour cannot see it.
/// With nothing visible and exactly one such receiver, it is picked
/// automatically.
///
/// A service target that vanishes from the browse results is kept for
/// `service_loss_grace` seconds (a receiver app restart re-registers the
/// same name within about a second).
#[derive(Clone, Debug, PartialEq)]
pub struct ReceiverSelection {
    service_loss_grace: f64,
    visible_services: Vec<String>,
    stored_selection: Option<String>,
    manual_host: String,
    stored_host: Option<String>,
    remote_reachable: BTreeSet<String>,
    target: Option<ReceiverTarget>,
    status: ReceiverSelectionStatus,
    /// When the current service target dropped out of the browse results.
    target_missing_since: Option<f64>,
}

impl ReceiverSelection {
    pub const DEFAULT_SERVICE_LOSS_GRACE: f64 = 2.0;

    /// Swift `init(storedSelection:manualHost:now:)` with the defaults (no
    /// stored host, nothing remote-reachable, default grace).
    pub fn new(stored_selection: Option<&str>, manual_host: &str, now: f64) -> Self {
        Self::with_options(stored_selection, manual_host, None, BTreeSet::new(), Self::DEFAULT_SERVICE_LOSS_GRACE, now)
    }

    pub fn with_options(
        stored_selection: Option<&str>,
        manual_host: &str,
        stored_host: Option<&str>,
        remote_reachable: BTreeSet<String>,
        service_loss_grace: f64,
        now: f64,
    ) -> Self {
        let mut selection = ReceiverSelection {
            service_loss_grace,
            visible_services: Vec::new(),
            stored_selection: normalized(stored_selection),
            manual_host: trim_whitespaces(manual_host).to_owned(),
            stored_host: normalized(stored_host.map(trim_whitespaces)),
            remote_reachable,
            target: None,
            status: ReceiverSelectionStatus::NoReceiver,
            target_missing_since: None,
        };
        selection.recompute(now);
        selection
    }

    pub fn service_loss_grace(&self) -> f64 {
        self.service_loss_grace
    }

    /// Visible receivers, sorted and de-duplicated.
    pub fn visible_services(&self) -> &[String] {
        &self.visible_services
    }

    pub fn stored_selection(&self) -> Option<&str> {
        self.stored_selection.as_deref()
    }

    pub fn manual_host(&self) -> &str {
        &self.manual_host
    }

    /// Host chosen explicitly (overrides every Bonjour receiver).
    pub fn stored_host(&self) -> Option<&str> {
        self.stored_host.as_deref()
    }

    /// Receivers reachable without Bonjour (tailnet addresses known).
    pub fn remote_reachable(&self) -> &BTreeSet<String> {
        &self.remote_reachable
    }

    pub fn target(&self) -> Option<&ReceiverTarget> {
        self.target.as_ref()
    }

    pub fn status(&self) -> &ReceiverSelectionStatus {
        &self.status
    }

    /// New browse results (the full current set).
    pub fn update_visible_services<I>(&mut self, names: I, now: f64)
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let unique: BTreeSet<String> = names.into_iter().map(Into::into).collect();
        self.visible_services = unique.into_iter().collect();
        self.recompute(now);
    }

    /// The user picked a receiver (None = automatic). Clears a chosen host.
    pub fn select(&mut self, name: Option<&str>, now: f64) {
        self.stored_selection = normalized(name);
        self.stored_host = None;
        self.recompute(now);
    }

    /// The user chose a host explicitly (None = back to the receivers).
    /// Clears the stored receiver selection.
    pub fn select_host(&mut self, host: Option<&str>, now: f64) {
        self.stored_host = normalized(host.map(trim_whitespaces));
        if self.stored_host.is_some() {
            self.stored_selection = None;
        }
        self.recompute(now);
    }

    /// Receivers whose tailnet addresses are known.
    pub fn update_remote_reachable<I>(&mut self, names: I, now: f64)
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let names: BTreeSet<String> = names.into_iter().map(Into::into).collect();
        if names == self.remote_reachable {
            return;
        }
        self.remote_reachable = names;
        self.recompute(now);
    }

    pub fn set_manual_host(&mut self, host: &str, now: f64) {
        self.manual_host = trim_whitespaces(host).to_owned();
        self.recompute(now);
    }

    /// Re-evaluates time-based rules (the loss grace); call periodically.
    pub fn tick(&mut self, now: f64) {
        self.recompute(now);
    }

    // MARK: - Decision

    fn recompute(&mut self, now: f64) {
        let previous = self.target.clone();
        let previous_was_automatic = matches!(self.status, ReceiverSelectionStatus::Target { automatic: true, .. });

        if let Some(host) = self.stored_host.clone() {
            self.set(ReceiverTarget::Host(host), false);
            return;
        }
        if let Some(stored) = self.stored_selection.clone() {
            if self.is_visible(&stored)
                || self.keeps_missing_service(&stored, previous.as_ref(), now)
                || self.remote_reachable.contains(&stored)
            {
                self.set(ReceiverTarget::Service(stored), false);
            } else {
                self.clear(ReceiverSelectionStatus::Looking(stored));
            }
            return;
        }

        // Automatic: stay on the receiver already picked while it is visible
        // (or within the grace), even when a second one appears.
        if previous_was_automatic {
            if let Some(ReceiverTarget::Service(current)) = previous.clone() {
                if self.is_visible(&current)
                    || self.keeps_missing_service(&current, previous.as_ref(), now)
                    || self.remote_reachable.contains(&current)
                {
                    self.set(ReceiverTarget::Service(current), true);
                    return;
                }
            }
        }
        if self.visible_services.len() == 1 {
            self.set(ReceiverTarget::Service(self.visible_services[0].clone()), true);
            return;
        }
        if self.visible_services.is_empty() && self.remote_reachable.len() == 1 {
            if let Some(only) = self.remote_reachable.first().cloned() {
                self.set(ReceiverTarget::Service(only), true);
                return;
            }
        }
        if !self.manual_host.is_empty() {
            self.set(ReceiverTarget::Host(self.manual_host.clone()), false);
            return;
        }
        let status = if self.visible_services.is_empty() {
            ReceiverSelectionStatus::NoReceiver
        } else {
            ReceiverSelectionStatus::ChooseReceiver { count: self.visible_services.len() }
        };
        self.clear(status);
    }

    fn is_visible(&self, name: &str) -> bool {
        self.visible_services.iter().any(|service| service == name)
    }

    /// True while `name` is the current service target and has been missing
    /// from the browse results for less than the grace interval.
    fn keeps_missing_service(&mut self, name: &str, previous: Option<&ReceiverTarget>, now: f64) -> bool {
        if !matches!(previous, Some(ReceiverTarget::Service(current)) if current == name) {
            return false;
        }
        let missing_since = *self.target_missing_since.get_or_insert(now);
        now - missing_since < self.service_loss_grace
    }

    fn set(&mut self, new_target: ReceiverTarget, automatic: bool) {
        match &new_target {
            ReceiverTarget::Service(name) if self.is_visible(name) => self.target_missing_since = None,
            ReceiverTarget::Host(_) => self.target_missing_since = None,
            ReceiverTarget::Service(_) => {}
        }
        self.target = Some(new_target.clone());
        self.status = ReceiverSelectionStatus::Target { target: new_target, automatic };
    }

    fn clear(&mut self, new_status: ReceiverSelectionStatus) {
        self.target = None;
        self.target_missing_since = None;
        self.status = new_status;
    }
}

fn normalized(name: Option<&str>) -> Option<String> {
    name.filter(|name| !name.is_empty()).map(str::to_owned)
}

/// Keepalive-based liveness of the sender's connection (Swift
/// `ReceiverLiveness`). The receiver answers an arriving audio stream with a
/// "MABK" keepalive every 20 ms, so a connection that keeps sending without
/// hearing one back for `timeout` seconds is talking to a stale address:
/// recreate it, which makes the system resolve the Bonjour service again.
pub struct ReceiverLiveness;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LivenessState {
    /// Waiting for the path / the first keepalive.
    Connecting,
    /// Keepalives arriving.
    Alive,
    /// Nothing sent recently (no audio playing), so nothing to judge.
    Idle,
    /// Timed out: the connection is being recreated.
    NoResponse,
}

impl LivenessState {
    /// The Swift raw value.
    pub fn raw_value(self) -> &'static str {
        match self {
            LivenessState::Connecting => "connecting",
            LivenessState::Alive => "alive",
            LivenessState::Idle => "idle",
            LivenessState::NoResponse => "noResponse",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LivenessDecision {
    Keep,
    Reconnect,
}

impl ReceiverLiveness {
    pub const DEFAULT_TIMEOUT: f64 = DEFAULT_LIVENESS_TIMEOUT;

    /// [`Self::assess_with_timeout`] with [`Self::DEFAULT_TIMEOUT`].
    pub fn assess(
        connection_age: f64,
        is_ready: bool,
        keepalive_age: Option<f64>,
        unanswered_send_age: Option<f64>,
    ) -> (LivenessState, LivenessDecision) {
        Self::assess_with_timeout(connection_age, is_ready, keepalive_age, unanswered_send_age, Self::DEFAULT_TIMEOUT)
    }

    /// - `connection_age`: seconds since this connection was created.
    /// - `is_ready`: whether the connection is in the ready state.
    /// - `keepalive_age`: seconds since the last keepalive on this
    ///   connection (None = none yet).
    /// - `unanswered_send_age`: seconds since the first datagram sent after
    ///   the last keepalive (None = nothing sent since then).
    pub fn assess_with_timeout(
        connection_age: f64,
        is_ready: bool,
        keepalive_age: Option<f64>,
        unanswered_send_age: Option<f64>,
        timeout: f64,
    ) -> (LivenessState, LivenessDecision) {
        let timed_out = || {
            if connection_age >= timeout {
                (LivenessState::NoResponse, LivenessDecision::Reconnect)
            } else {
                (LivenessState::Connecting, LivenessDecision::Keep)
            }
        };
        if !is_ready {
            // Stuck resolving, waiting for a path, or failed: retry with a
            // fresh connection (and a fresh resolution) every `timeout`.
            return timed_out();
        }
        if unanswered_send_age.is_some_and(|unanswered| unanswered >= timeout) {
            return timed_out();
        }
        if keepalive_age.is_some_and(|age| age < timeout) {
            return (LivenessState::Alive, LivenessDecision::Keep);
        }
        if unanswered_send_age.is_none() {
            (LivenessState::Idle, LivenessDecision::Keep)
        } else {
            (LivenessState::Connecting, LivenessDecision::Keep)
        }
    }
}

/// A source of random 64-bit words for [`ReceiverService::make_suffix`]
/// (Swift `RandomNumberGenerator`). The app injects a system generator;
/// tests inject a seeded one.
pub trait RandomSource {
    fn next_u64(&mut self) -> u64;

    /// A value in `0..upper_bound`, drawn exactly like Swift's
    /// `RandomNumberGenerator.next(upperBound:)` (Lemire's method), so a
    /// seeded generator gives the same result in both languages.
    fn next_below(&mut self, upper_bound: u64) -> u64 {
        assert!(upper_bound != 0, "upper_bound must be non-zero");
        let mut product = u128::from(self.next_u64()) * u128::from(upper_bound);
        if (product as u64) < upper_bound {
            let threshold = upper_bound.wrapping_neg() % upper_bound;
            while (product as u64) < threshold {
                product = u128::from(self.next_u64()) * u128::from(upper_bound);
            }
        }
        (product >> 64) as u64
    }
}

impl<F: FnMut() -> u64> RandomSource for F {
    fn next_u64(&mut self) -> u64 {
        self()
    }
}

/// Bonjour identity of a receiver (Swift `ReceiverService`): the service
/// type both apps agree on, the TXT protocol version, and the rules for
/// building a stable, unique service name.
pub struct ReceiverService;

impl ReceiverService {
    /// DNS-SD service type advertised by the receiver's UDP listener.
    pub const TYPE: &'static str = "_macaudiobridge._udp";
    /// Browse / resolve domain.
    pub const DOMAIN: &'static str = "local.";
    /// UDP port the receiver binds first; Bonjour carries the actual port.
    pub const PREFERRED_PORT: u16 = 49_000;
    /// TXT key carrying the wire-protocol version.
    pub const VERSION_KEY: &'static str = "v";
    /// TXT value. Not bumped with the datagram v5/v6 changes; kept for
    /// compatibility (docs/protocol.md, Discrepancies 3).
    pub const PROTOCOL_VERSION: &'static str = "4";
    /// Name used when the device reports an empty name.
    pub const FALLBACK_DEVICE_NAME: &'static str = "iPhone";
    /// Length of the persisted random suffix that keeps the name unique.
    pub const SUFFIX_LENGTH: usize = 4;
    /// DNS-SD instance names are limited to 63 UTF-8 bytes.
    pub const MAX_NAME_BYTES: usize = 63;
    /// Suffix alphabet without look-alike characters (0/O, 1/I/L).
    pub const SUFFIX_ALPHABET: &'static str = "23456789ABCDEFGHJKMNPQRSTUVWXYZ";

    /// Whether a discovered receiver speaks our protocol. A missing version
    /// is accepted: the TXT record can arrive after the service itself.
    pub fn is_compatible(version: Option<&str>) -> bool {
        version.map_or(true, |version| version == Self::PROTOCOL_VERSION)
    }

    /// A random suffix, generated once per install and persisted by the app.
    pub fn make_suffix<R: RandomSource + ?Sized>(generator: &mut R) -> String {
        let alphabet = Self::SUFFIX_ALPHABET.as_bytes();
        (0..Self::SUFFIX_LENGTH)
            .map(|_| char::from(alphabet[generator.next_below(alphabet.len() as u64) as usize]))
            .collect()
    }

    /// Whether a persisted suffix is still usable (else the app regenerates it).
    pub fn is_valid_suffix(suffix: &str) -> bool {
        suffix.chars().count() == Self::SUFFIX_LENGTH && suffix.chars().all(|c| Self::SUFFIX_ALPHABET.contains(c))
    }

    /// "<device name> <suffix>", e.g. "iPhone 7KQ2". The suffix tells two
    /// phones apart (iOS 16+ reports the generic "iPhone"); it is persisted,
    /// so the name stays stable. The device-name part is trimmed so the
    /// whole name fits 63 UTF-8 bytes.
    ///
    /// Trimming removes one `char` at a time; Swift removes one grapheme
    /// cluster (`Character`), which differs only for multi-scalar clusters
    /// cut at the budget boundary.
    pub fn service_name(device_name: &str, suffix: &str) -> String {
        let mut base = device_name.trim().to_owned();
        if base.is_empty() {
            base = Self::FALLBACK_DEVICE_NAME.to_owned();
        }
        let budget = Self::MAX_NAME_BYTES as isize - suffix.len() as isize - 1;
        // Swift `String.removeLast()` drops a whole grapheme cluster.
        while base.len() as isize > budget && !base.is_empty() {
            let last = base.grapheme_indices(true).next_back().map_or(0, |(index, _)| index);
            base.truncate(last);
        }
        let mut base = trim_whitespaces(&base).to_owned();
        if base.is_empty() {
            base = Self::FALLBACK_DEVICE_NAME.to_owned();
        }
        format!("{base} {suffix}")
    }
}
