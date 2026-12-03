//! Keeping one authenticated session per paired peer (M8.2,
//! `docs/m8-spec.md` section 6.1): who dials, when to retry, when a quiet
//! link counts as dead, and which of two crossing sessions survives.
//!
//! Sans-I/O like the rest of the core: the caller feeds the clock and the
//! results of its dials, and carries out the returned [`Decision`]s.

use std::net::SocketAddr;

use crate::PeerId;

/// Retry and liveness timing, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Wait before the first retry after a failed dial; doubles per
    /// failure up to [`max_retry_ms`](Self::max_retry_ms).
    pub first_retry_ms: u64,
    pub max_retry_ms: u64,
    /// The peer with the lower id dials at once; the other one waits this
    /// long for that dial before it dials itself, so crossing dials are
    /// rare (and harmless: see [`Supervisor::adopt`]).
    pub higher_id_grace_ms: u64,
    /// A `Ping` goes out when nothing was heard for this long.
    pub ping_interval_ms: u64,
    /// Nothing heard for this long: the link is dead and is dropped.
    pub dead_after_ms: u64,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self { first_retry_ms: 1_000, max_retry_ms: 30_000, higher_id_grace_ms: 3_000, ping_interval_ms: 5_000, dead_after_ms: 15_000 }
    }
}

impl ReconnectPolicy {
    /// The wait before retry number `failures` (1 = after the first failed
    /// dial).
    pub fn retry_delay(&self, failures: u32) -> u64 {
        let shift = failures.saturating_sub(1).min(20);
        self.first_retry_ms.saturating_mul(1u64 << shift).min(self.max_retry_ms)
    }
}

/// One established session, as the supervisor tells sessions apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionKey {
    /// Unique per session within this process.
    pub serial: u64,
    /// The peer that dialed (sent the first `Hello`).
    pub initiator: PeerId,
}

/// What the caller must do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Open a session to the first of these addresses that answers, then
    /// report [`Supervisor::adopt`] or [`Supervisor::dial_failed`].
    Dial(Vec<SocketAddr>),
    /// Send a `Ping` on this session.
    Ping(u64),
    /// Close this session (nothing heard for too long); report
    /// [`Supervisor::closed`] once it is gone.
    Drop(u64),
}

/// Answer to [`Supervisor::adopt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adopt {
    /// Use the new session; close the replaced one, if any.
    Accept { replaced: Option<u64> },
    /// Keep the current session; close the new one.
    Reject,
}

/// What the user sees about a peer's link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStatus {
    /// No address known and no session.
    Offline,
    /// An address is known; a dial is due at the given time.
    Waiting { retry_at: u64 },
    Connecting,
    Online,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Waiting { dial_at: u64 },
    Dialing,
    Online { session: SessionKey, since: u64 },
}

/// The link to one paired peer.
#[derive(Debug, Clone)]
pub struct Supervisor {
    local: PeerId,
    peer: PeerId,
    policy: ReconnectPolicy,
    addresses: Vec<SocketAddr>,
    state: State,
    failures: u32,
    last_heard: u64,
    last_ping: u64,
    ping_token: u64,
}

impl Supervisor {
    pub fn new(local: PeerId, peer: PeerId, policy: ReconnectPolicy) -> Self {
        Self { local, peer, policy, addresses: Vec::new(), state: State::Idle, failures: 0, last_heard: 0, last_ping: 0, ping_token: 0 }
    }

    pub fn peer(&self) -> PeerId {
        self.peer
    }

    /// The current session, if online.
    pub fn session(&self) -> Option<SessionKey> {
        match self.state {
            State::Online { session, .. } => Some(session),
            _ => None,
        }
    }

    pub fn status(&self) -> LinkStatus {
        match self.state {
            State::Idle => LinkStatus::Offline,
            State::Waiting { dial_at } => LinkStatus::Waiting { retry_at: dial_at },
            State::Dialing => LinkStatus::Connecting,
            State::Online { .. } => LinkStatus::Online,
        }
    }

    pub fn addresses(&self) -> &[SocketAddr] {
        &self.addresses
    }

    fn first_dial_delay(&self) -> u64 {
        if self.local < self.peer {
            0
        } else {
            self.policy.higher_id_grace_ms
        }
    }

    /// Where the peer can be reached now (from discovery or the user); an
    /// empty list means "not reachable by dialing".
    pub fn set_addresses(&mut self, addresses: Vec<SocketAddr>, now: u64) {
        let changed = addresses != self.addresses;
        self.addresses = addresses;
        match self.state {
            State::Idle if !self.addresses.is_empty() => {
                self.state = State::Waiting { dial_at: now + self.first_dial_delay() };
            }
            State::Waiting { .. } if self.addresses.is_empty() => self.state = State::Idle,
            // New addresses (the peer moved networks): try them at once.
            State::Waiting { .. } if changed => {
                self.failures = 0;
                self.state = State::Waiting { dial_at: now + self.first_dial_delay() };
            }
            _ => {}
        }
    }

    /// The user wants this peer now (a handoff is waiting): dial without
    /// the grace or the backoff.
    pub fn request_now(&mut self, now: u64) {
        if let State::Waiting { .. } = self.state {
            self.state = State::Waiting { dial_at: now };
        }
    }

    /// Advances the clock.
    pub fn tick(&mut self, now: u64) -> Vec<Decision> {
        match self.state {
            State::Waiting { dial_at } if now >= dial_at && !self.addresses.is_empty() => {
                self.state = State::Dialing;
                vec![Decision::Dial(self.addresses.clone())]
            }
            State::Online { session, .. } => {
                let quiet = now.saturating_sub(self.last_heard);
                if quiet >= self.policy.dead_after_ms {
                    vec![Decision::Drop(session.serial)]
                } else if quiet >= self.policy.ping_interval_ms && now.saturating_sub(self.last_ping) >= self.policy.ping_interval_ms {
                    self.last_ping = now;
                    self.ping_token = self.ping_token.wrapping_add(1);
                    vec![Decision::Ping(session.serial)]
                } else {
                    vec![]
                }
            }
            _ => vec![],
        }
    }

    /// The next ping token (sent with [`Decision::Ping`]).
    pub fn ping_token(&self) -> u64 {
        self.ping_token
    }

    /// The dial from [`Decision::Dial`] found no peer or failed its
    /// handshake.
    pub fn dial_failed(&mut self, now: u64) {
        if self.state != State::Dialing {
            return;
        }
        self.failures = self.failures.saturating_add(1);
        self.state = if self.addresses.is_empty() {
            State::Idle
        } else {
            State::Waiting { dial_at: now + self.policy.retry_delay(self.failures) }
        };
    }

    /// A session with this peer is established (dialed by either side).
    ///
    /// With a session already open, both computers keep the same one, with
    /// no further message: the session dialed by the **lower peer id**
    /// wins; two sessions dialed by the same side mean that side gave the
    /// old one up, so the newer wins.
    pub fn adopt(&mut self, session: SessionKey, now: u64) -> Adopt {
        let replaced = match self.state {
            State::Online { session: current, .. } => {
                let keep_new = current.initiator == session.initiator || session.initiator < current.initiator;
                if !keep_new {
                    return Adopt::Reject;
                }
                Some(current.serial)
            }
            _ => None,
        };
        self.state = State::Online { session, since: now };
        self.last_heard = now;
        self.last_ping = now;
        Adopt::Accept { replaced }
    }

    /// Something arrived on `serial`.
    pub fn heard(&mut self, serial: u64, now: u64) {
        if let State::Online { session, .. } = self.state {
            if session.serial == serial {
                self.last_heard = self.last_heard.max(now);
            }
        }
    }

    /// Session `serial` is gone. Only the current session changes the
    /// state; a replaced one going away is expected.
    pub fn closed(&mut self, serial: u64, now: u64) {
        let State::Online { session, since } = self.state else { return };
        if session.serial != serial {
            return;
        }
        // A session that lived a while resets the backoff; one that drops
        // right away counts as a failure, so a peer that keeps closing
        // does not cause a dial loop.
        if now.saturating_sub(since) >= self.policy.dead_after_ms {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
        }
        let delay = if self.failures == 0 { self.first_dial_delay() } else { self.policy.retry_delay(self.failures).max(self.first_dial_delay()) };
        self.state = if self.addresses.is_empty() { State::Idle } else { State::Waiting { dial_at: now + delay } };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOW: PeerId = PeerId([0x10; 16]);
    const HIGH: PeerId = PeerId([0xf0; 16]);

    fn addr() -> Vec<SocketAddr> {
        vec!["127.0.0.1:50000".parse().unwrap()]
    }

    fn policy() -> ReconnectPolicy {
        ReconnectPolicy { first_retry_ms: 100, max_retry_ms: 1_000, higher_id_grace_ms: 500, ping_interval_ms: 2_000, dead_after_ms: 6_000 }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let p = policy();
        assert_eq!((1..=6).map(|n| p.retry_delay(n)).collect::<Vec<_>>(), vec![100, 200, 400, 800, 1_000, 1_000]);
        assert_eq!(p.retry_delay(u32::MAX), 1_000);
    }

    #[test]
    fn lower_id_dials_at_once_higher_id_after_the_grace() {
        let mut low = Supervisor::new(LOW, HIGH, policy());
        let mut high = Supervisor::new(HIGH, LOW, policy());
        assert!(low.tick(0).is_empty(), "no address yet");
        low.set_addresses(addr(), 0);
        high.set_addresses(addr(), 0);
        assert_eq!(low.tick(0), vec![Decision::Dial(addr())]);
        assert_eq!(low.status(), LinkStatus::Connecting);
        assert!(high.tick(499).is_empty());
        assert_eq!(high.status(), LinkStatus::Waiting { retry_at: 500 });
        assert_eq!(high.tick(500), vec![Decision::Dial(addr())]);
    }

    #[test]
    fn request_now_skips_grace_and_backoff() {
        let mut high = Supervisor::new(HIGH, LOW, policy());
        high.set_addresses(addr(), 0);
        high.request_now(10);
        assert_eq!(high.tick(10), vec![Decision::Dial(addr())]);
        high.dial_failed(20);
        high.request_now(21);
        assert_eq!(high.tick(21), vec![Decision::Dial(addr())]);
    }

    #[test]
    fn failed_dials_back_off_and_success_resets_after_a_stable_session() {
        let mut s = Supervisor::new(LOW, HIGH, policy());
        s.set_addresses(addr(), 0);
        let mut now = 0;
        let mut waits = Vec::new();
        for _ in 0..5 {
            assert_eq!(s.tick(now), vec![Decision::Dial(addr())]);
            s.dial_failed(now);
            let LinkStatus::Waiting { retry_at } = s.status() else { panic!("{:?}", s.status()) };
            waits.push(retry_at - now);
            assert!(s.tick(retry_at - 1).is_empty());
            now = retry_at;
        }
        assert_eq!(waits, vec![100, 200, 400, 800, 1_000]);
        assert_eq!(s.tick(now), vec![Decision::Dial(addr())]);
        assert_eq!(s.adopt(SessionKey { serial: 1, initiator: LOW }, now), Adopt::Accept { replaced: None });
        // A long session, then a drop: redial at once.
        s.heard(1, now + 5_000);
        s.closed(1, now + 7_000);
        assert_eq!(s.status(), LinkStatus::Waiting { retry_at: now + 7_000 });
    }

    #[test]
    fn a_session_that_drops_at_once_counts_as_a_failure() {
        let mut s = Supervisor::new(LOW, HIGH, policy());
        s.set_addresses(addr(), 0);
        s.tick(0);
        s.adopt(SessionKey { serial: 1, initiator: LOW }, 0);
        s.closed(1, 50);
        assert_eq!(s.status(), LinkStatus::Waiting { retry_at: 150 });
        s.tick(150);
        s.adopt(SessionKey { serial: 2, initiator: LOW }, 150);
        s.closed(2, 160);
        assert_eq!(s.status(), LinkStatus::Waiting { retry_at: 360 });
    }

    #[test]
    fn pings_when_quiet_and_drops_a_dead_link() {
        let mut s = Supervisor::new(LOW, HIGH, policy());
        s.adopt(SessionKey { serial: 7, initiator: HIGH }, 0);
        assert!(s.tick(1_999).is_empty());
        assert_eq!(s.tick(2_000), vec![Decision::Ping(7)]);
        assert!(s.tick(2_500).is_empty(), "one ping per interval");
        s.heard(7, 2_600);
        assert!(s.tick(4_000).is_empty());
        assert_eq!(s.tick(4_600), vec![Decision::Ping(7)]);
        s.heard(99, 5_000); // another session's traffic does not count
        assert_eq!(s.tick(8_600), vec![Decision::Drop(7)]);
        // Without an address the peer goes offline until it dials again.
        s.closed(7, 8_700);
        assert_eq!(s.status(), LinkStatus::Offline);
    }

    #[test]
    fn crossing_sessions_settle_on_the_one_the_lower_id_dialed() {
        let from_low = SessionKey { serial: 1, initiator: LOW };
        let from_high = SessionKey { serial: 2, initiator: HIGH };
        for (first, second) in [(from_low, from_high), (from_high, from_low)] {
            for local in [LOW, HIGH] {
                let peer = if local == LOW { HIGH } else { LOW };
                let mut s = Supervisor::new(local, peer, policy());
                assert_eq!(s.adopt(first, 0), Adopt::Accept { replaced: None });
                let answer = s.adopt(second, 1);
                if second.initiator == LOW {
                    assert_eq!(answer, Adopt::Accept { replaced: Some(first.serial) });
                } else {
                    assert_eq!(answer, Adopt::Reject);
                }
                assert_eq!(s.session(), Some(from_low), "both computers keep the same session");
            }
        }
    }

    #[test]
    fn a_redial_by_the_same_side_replaces_the_old_session() {
        let mut s = Supervisor::new(HIGH, LOW, policy());
        s.adopt(SessionKey { serial: 1, initiator: HIGH }, 0);
        assert_eq!(s.adopt(SessionKey { serial: 2, initiator: HIGH }, 5), Adopt::Accept { replaced: Some(1) });
        // The replaced session going away changes nothing.
        s.closed(1, 6);
        assert_eq!(s.status(), LinkStatus::Online);
        assert_eq!(s.session().unwrap().serial, 2);
    }

    #[test]
    fn a_late_dial_failure_does_not_touch_an_adopted_session() {
        let mut s = Supervisor::new(LOW, HIGH, policy());
        s.set_addresses(addr(), 0);
        s.tick(0);
        s.adopt(SessionKey { serial: 3, initiator: HIGH }, 1);
        s.dial_failed(2);
        assert_eq!(s.status(), LinkStatus::Online);
    }

    #[test]
    fn address_changes_restart_the_wait_and_removal_goes_offline() {
        let mut s = Supervisor::new(LOW, HIGH, policy());
        s.set_addresses(addr(), 0);
        s.tick(0);
        s.dial_failed(0);
        s.tick(100);
        s.dial_failed(100);
        assert_eq!(s.status(), LinkStatus::Waiting { retry_at: 300 });
        s.set_addresses(vec!["127.0.0.1:50001".parse().unwrap()], 150);
        assert_eq!(s.status(), LinkStatus::Waiting { retry_at: 150 });
        s.set_addresses(vec![], 160);
        assert_eq!(s.status(), LinkStatus::Offline);
        assert!(s.tick(1_000).is_empty());
    }
}
