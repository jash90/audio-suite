//! The sender's side of switching between several senders and phones
//! (Swift `SenderController+Remote.swift`, "Takeover (Mac-initiated)").
//!
//! The phone arbitrates (`bridge_proto::arbiter::SourceArbiter`); the sender
//! carries out `connect` / `release` and, after an explicit action on this
//! computer, tells the phone it took over with a `claim`:
//! - [`PendingClaim`]: armed by the explicit action (Swift: the user picks
//!   our output, or "Resume streaming" after a release; the desktop sender
//!   has only the latter). Sent once streaming to that phone's receiver has
//!   started, before the status that reports it, to every session of that
//!   receiver; dropped after [`PendingClaim::LIFETIME`] seconds or by a
//!   phone's `connect` / `release`. Launching the sender is not an explicit
//!   action (Swift `OutputRestoreModel`: the first observation is never a
//!   transition), so a start never claims a phone.
//! - [`streams_to`]: whether the current stream goes to a phone (its
//!   receiver service, or a chosen host that is one of its tailnet
//!   addresses), which decides `streamingToYou` and whether that phone may
//!   stop the stream.

use bridge_proto::control::PhoneHello;
use bridge_proto::selection::ReceiverTarget;
use bridge_proto::trust::NetworkAddress;

use crate::sender_control::SessionId;

/// A `claim` waiting for the stream to start (Swift `pendingClaimSince`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PendingClaim {
    since: Option<f64>,
}

impl PendingClaim {
    /// Swift `claimLifetime`.
    pub const LIFETIME: f64 = 10.0;

    pub fn arm(&mut self, now: f64) {
        self.since = Some(now);
    }

    pub fn clear(&mut self) {
        self.since = None;
    }

    pub fn is_pending(&self) -> bool {
        self.since.is_some()
    }

    /// Swift `sendPendingClaim`: the sessions to send `claim` to now, given
    /// the receiver service being streamed to and each session's receiver
    /// service. An expired claim is dropped; one that finds no session of
    /// the streamed receiver stays pending.
    pub fn take_due<'a>(
        &mut self,
        now: f64,
        streaming_service: Option<&str>,
        sessions: impl IntoIterator<Item = (SessionId, &'a str)>,
    ) -> Vec<SessionId> {
        let Some(since) = self.since else { return Vec::new() };
        if now - since > Self::LIFETIME {
            self.since = None;
            return Vec::new();
        }
        let Some(service) = streaming_service else { return Vec::new() };
        let targets: Vec<SessionId> =
            sessions.into_iter().filter(|(_, receiver)| *receiver == service).map(|(id, _)| id).collect();
        if !targets.is_empty() {
            self.since = None;
        }
        targets
    }
}

/// Swift `isStreaming(to:)`: the stream (`active`, `None` when not
/// streaming) goes to this phone's receiver service, or to a chosen host
/// standing for one of the phone's tailnet addresses (`host_addresses`
/// expands a host: an IP literal is itself, a Tailscale peer name its
/// addresses).
pub fn streams_to(
    active: Option<&ReceiverTarget>,
    hello: &PhoneHello,
    host_addresses: impl Fn(&str) -> Vec<String>,
) -> bool {
    match active {
        None => false,
        Some(ReceiverTarget::Service(name)) => *name == hello.receiver_service,
        Some(ReceiverTarget::Host(host)) => {
            let phone = hello.tailnet_addresses.as_deref().unwrap_or(&[]);
            !phone.is_empty() && host_addresses(host).iter().any(|address| phone.contains(address))
        }
    }
}

/// The addresses an IP-literal host stands for (itself); names go through
/// the Tailscale peer list (see `InternetMode::addresses_for_host`).
pub fn literal_addresses(host: &str) -> Option<Vec<String>> {
    NetworkAddress::is_ip_literal(host).then(|| vec![host.to_owned()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_goes_to_the_sessions_of_the_streamed_receiver_once() {
        let mut claim = PendingClaim::default();
        assert!(claim.take_due(0.0, Some("A"), [(1, "A")]).is_empty(), "nothing armed");
        claim.arm(1.0);
        // Not streaming yet: stays pending.
        assert!(claim.take_due(2.0, None, [(1, "A")]).is_empty());
        assert!(claim.is_pending());
        // Streaming to a receiver without a session: still pending.
        assert!(claim.take_due(3.0, Some("B"), [(1, "A")]).is_empty());
        assert!(claim.is_pending());
        assert_eq!(claim.take_due(4.0, Some("A"), [(1, "A"), (2, "B"), (3, "A")]), vec![1, 3]);
        assert!(!claim.is_pending());
        assert!(claim.take_due(5.0, Some("A"), [(1, "A")]).is_empty(), "sent once");
    }

    #[test]
    fn a_claim_expires_after_its_lifetime() {
        let mut claim = PendingClaim::default();
        claim.arm(0.0);
        assert!(claim.take_due(PendingClaim::LIFETIME + 0.1, Some("A"), [(1, "A")]).is_empty());
        assert!(!claim.is_pending());
    }

    #[test]
    fn a_host_target_streams_to_the_phone_owning_the_address() {
        let mut hello = PhoneHello::new("P1", "Phone", "Receiver A");
        let host = ReceiverTarget::Host("100.64.0.7".into());
        let expand = |h: &str| literal_addresses(h).unwrap_or_default();
        assert!(!streams_to(Some(&host), &hello, expand), "no tailnet addresses in the hello");
        hello.tailnet_addresses = Some(vec!["100.64.0.7".into(), "fd7a:115c:a1e0::7".into()]);
        assert!(streams_to(Some(&host), &hello, expand));
        assert!(!streams_to(Some(&ReceiverTarget::Host("100.64.0.8".into())), &hello, expand));
        assert!(streams_to(Some(&ReceiverTarget::Service("Receiver A".into())), &hello, expand));
        assert!(!streams_to(None, &hello, expand));
    }
}
