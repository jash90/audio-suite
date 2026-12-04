//! Which concrete address the sender's audio goes to: the local path or
//! the phone's tailnet address (Swift `SenderController+Internet.swift`:
//! `makeFailover`, `resolveConcreteTarget`, `updateInternetPath`).
//!
//! One decision owns the socket target. Per logical target (a receiver
//! service) a [`PathFailover`] picks Local or Remote:
//! - Local: an address of the receiver on this side of the Internet,
//!   chosen by a local-only [`ReceiverEndpoint`] exactly as before (LAN
//!   before other, the phone's session address first within a kind, sticky
//!   until the liveness check says Reconnect).
//! - Remote: one of the phone's tailnet addresses (from its hello, plus the
//!   address of a control session that came over the tailnet), on the
//!   receiver's port.
//!
//! The failover's rules keep it from flapping: a failed local path comes
//! back only on fresh evidence, either the local path reappearing after
//! being gone for [`ReceiverPath::LOCAL_LOSS_HOLD`] seconds (Swift: the
//! Bonjour service announced again) or a control session of that phone
//! from the LAN once the local backoff (10 s, doubling up to 300 s) has
//! passed. "Local available" is the browse listing the receiver with a
//! usable address or a LAN control session of its phone (mdns-sd can miss
//! a receiver that is plainly on the LAN), held for
//! [`ReceiverPath::LOCAL_LOSS_HOLD`] so a control session reconnecting
//! does not count as fresh evidence.
//!
//! Host targets (a chosen IP literal) have no failover: the address is the
//! host on the receiver port ([`ReceiverService::PREFERRED_PORT`] unless
//! [`ReceiverPath::set_host_port`] says otherwise). Host names are not
//! resolved here (the control thread must not block on DNS).

use std::net::{IpAddr, SocketAddr};

use bridge_proto::failover::{Path, PathFailover};
use bridge_proto::selection::{ReceiverService, ReceiverTarget};
use bridge_proto::trust::{NetworkAddress, NetworkAddressKind};
use discovery::BrowseEvent;

use crate::receiver_endpoint::ReceiverEndpoint;

/// What the runner knows about the phone of the target, each pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct PathInputs<'a> {
    /// Peer address of the control session of the phone receiving on the
    /// target (proven reachable; carries the IPv6 scope id).
    pub session_peer: Option<SocketAddr>,
    /// The phone's tailnet addresses (its hello, via the tailnet book).
    pub tailnet_addresses: &'a [String],
    /// This computer can reach the tailnet ([`TailscaleState::tailnet_usable`]).
    /// Without it there is no remote path: a phone's tailnet address would
    /// only cost a WAN timeout on every LAN failure.
    ///
    /// [`TailscaleState::tailnet_usable`]: crate::sender_internet::TailscaleState::tailnet_usable
    pub tailnet_usable: bool,
}

impl PathInputs<'_> {
    fn session_kind(&self) -> Option<NetworkAddressKind> {
        self.session_peer.map(|peer| NetworkAddress::kind_of(peer.ip()))
    }

    /// The control session comes from this side of the Internet.
    fn session_is_local(&self) -> bool {
        matches!(self.session_kind(), Some(NetworkAddressKind::Lan | NetworkAddressKind::Loopback))
    }

    /// The address of a control session that came over the tailnet.
    fn tailnet_session(&self) -> Option<String> {
        match (self.session_peer, self.session_kind()) {
            (Some(peer), Some(NetworkAddressKind::Tailnet)) => Some(peer.ip().to_string()),
            _ => None,
        }
    }
}

pub struct ReceiverPath {
    local: ReceiverEndpoint,
    target: Option<ReceiverTarget>,
    failover: Option<PathFailover>,
    /// The path `current` belongs to.
    path: Option<Path>,
    /// The address the UDP sender is pointed at.
    current: Option<SocketAddr>,
    /// When the local path was last seen for this target.
    local_seen_at: Option<f64>,
    /// Tailnet session addresses seen for this target (kept while the
    /// session is down, so the remote path does not vanish with it).
    session_tailnet: Vec<String>,
    /// The UDP port of a host target.
    host_port: u16,
}

impl Default for ReceiverPath {
    fn default() -> Self {
        Self::new()
    }
}

impl ReceiverPath {
    /// How long the local path counts as available after it was last seen.
    pub const LOCAL_LOSS_HOLD: f64 = 30.0;

    pub fn new() -> Self {
        Self {
            local: ReceiverEndpoint::local_only(),
            target: None,
            failover: None,
            path: None,
            current: None,
            local_seen_at: None,
            session_tailnet: Vec::new(),
            host_port: ReceiverService::PREFERRED_PORT,
        }
    }

    /// The port a host target is streamed to (`None`: the preferred
    /// receiver port). A change while streaming to a host reconnects on the
    /// next [`Self::update`].
    pub fn set_host_port(&mut self, port: Option<u16>) {
        let port = port.filter(|p| *p != 0).unwrap_or(ReceiverService::PREFERRED_PORT);
        if port == self.host_port {
            return;
        }
        self.host_port = port;
        if matches!(self.target, Some(ReceiverTarget::Host(_))) {
            // Seen as a new target: a fresh connection to the new port.
            self.target = None;
        }
    }

    /// Returns whether the set of visible names changed.
    pub fn browse_event(&mut self, event: BrowseEvent) -> bool {
        self.local.browse_event(event)
    }

    /// Visible receiver names.
    pub fn names(&self) -> Vec<String> {
        self.local.names()
    }

    /// The address the UDP sender is pointed at.
    pub fn current(&self) -> Option<SocketAddr> {
        self.current
    }

    /// Local or Remote (`None`: no service target).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_ref()
    }

    pub fn failover(&self) -> Option<&PathFailover> {
        self.failover.as_ref()
    }

    /// Called on every control poll. `Some(address)`: point the UDP sender
    /// at `address` (`None`: stop sending). A new target always gets a
    /// fresh connection; otherwise only a path change or the first address
    /// of a target moves the socket.
    pub fn update(
        &mut self,
        target: Option<&ReceiverTarget>,
        inputs: &PathInputs<'_>,
        now: f64,
    ) -> Option<Option<SocketAddr>> {
        if target != self.target.as_ref() {
            self.target = target.cloned();
            self.local.restart();
            self.local_seen_at = None;
            self.session_tailnet.clear();
            self.failover = match target {
                Some(ReceiverTarget::Service(name)) => {
                    let local = self.local_available(name, inputs, now);
                    let remote = self.remote_addresses(inputs);
                    let refs: Vec<&str> = remote.iter().map(String::as_str).collect();
                    Some(PathFailover::new(local, &refs, now))
                }
                _ => None,
            };
            let previous = self.current.take();
            self.path = None;
            self.refresh(target, inputs);
            return (self.current.is_some() || previous.is_some()).then_some(self.current);
        }
        if let Some(ReceiverTarget::Service(name)) = target {
            let local = self.local_available(name, inputs, now);
            let remote = self.remote_addresses(inputs);
            let refs: Vec<&str> = remote.iter().map(String::as_str).collect();
            let evidence = inputs.session_is_local();
            if let Some(failover) = self.failover.as_mut() {
                failover.set_local_available(local, now);
                failover.set_remote_addresses(&refs, now);
                if evidence {
                    failover.local_evidence(now);
                }
                failover.tick(now);
            }
        }
        self.refresh(target, inputs)
    }

    /// The liveness check said Reconnect: the current path failed (Swift
    /// `pathFailed`). Moves to the next path; on the local path with no
    /// other path, to the next local address. Always a fresh connection.
    pub fn reconnect(&mut self, target: Option<&ReceiverTarget>, inputs: &PathInputs<'_>, now: f64) -> Option<SocketAddr> {
        let before = self.path.clone();
        if let Some(failover) = self.failover.as_mut() {
            failover.path_failed(now);
        }
        let after = self.failover.as_ref().and_then(|f| f.current().cloned());
        if after == Some(Path::Local) && before == after {
            self.current = self.local.reconnect(target, inputs.session_peer);
        } else {
            self.current = None;
            self.refresh(target, inputs);
        }
        self.current
    }

    /// Keepalives arrive on the current path (Swift `pathAlive`).
    pub fn alive(&mut self, now: f64) {
        if let Some(failover) = self.failover.as_mut() {
            failover.path_alive(now);
        }
    }

    /// Remote candidates: the hello's tailnet addresses, then the tailnet
    /// session addresses seen for this target that the hello did not list;
    /// none while this computer has no tailnet.
    fn remote_addresses(&mut self, inputs: &PathInputs<'_>) -> Vec<String> {
        if !inputs.tailnet_usable {
            return Vec::new();
        }
        if let Some(address) = inputs.tailnet_session() {
            if !self.session_tailnet.contains(&address) {
                self.session_tailnet.push(address);
            }
        }
        let mut list: Vec<String> =
            inputs.tailnet_addresses.iter().filter(|a| NetworkAddress::is_tailnet(a)).cloned().collect();
        for address in &self.session_tailnet {
            if !list.contains(address) {
                list.push(address.clone());
            }
        }
        list
    }

    fn local_available(&mut self, name: &str, inputs: &PathInputs<'_>, now: f64) -> bool {
        if self.local.has_usable_address(name) || inputs.session_is_local() {
            self.local_seen_at = Some(now);
        }
        self.local_seen_at.is_some_and(|at| now - at < Self::LOCAL_LOSS_HOLD)
    }

    /// Points `current` at the failover's path; `Some` when it moved.
    fn refresh(&mut self, target: Option<&ReceiverTarget>, inputs: &PathInputs<'_>) -> Option<Option<SocketAddr>> {
        let path = self.failover.as_ref().and_then(|f| f.current().cloned());
        let path_changed = path != self.path;
        self.path = path.clone();
        let next = match path {
            Some(Path::Remote(address)) => {
                let port = match target {
                    Some(ReceiverTarget::Service(name)) => self.local.port_of(name),
                    _ => None,
                };
                address
                    .parse::<IpAddr>()
                    .ok()
                    .map(|ip| SocketAddr::new(ip, port.unwrap_or(ReceiverService::PREFERRED_PORT)))
            }
            Some(Path::Local) => {
                if path_changed {
                    // Back on the local path: resolve afresh.
                    self.local.restart();
                }
                self.local.update(target, inputs.session_peer).unwrap_or(self.local.current())
            }
            None => match target {
                Some(ReceiverTarget::Host(host)) => host
                    .trim_matches(|c| c == '[' || c == ']')
                    .parse::<IpAddr>()
                    .ok()
                    .map(|ip| SocketAddr::new(ip, self.host_port)),
                _ => None,
            },
        };
        if next == self.current {
            return None;
        }
        self.current = next;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};

    use discovery::ServiceInstance;

    use crate::sender_internet::{InternetMode, TailscaleState};

    const SERVICE: &str = "Test Phone K7Q2";
    const RECEIVER_PORT: u16 = 49_000;
    const PHONE_LAN: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 20);
    const PHONE_TAILNET: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 20);

    fn resolved(addresses: Vec<IpAddr>) -> BrowseEvent {
        BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: SERVICE.into(),
            host_name: "test-phone-1.local.".into(),
            addresses,
            port: RECEIVER_PORT,
            txt: vec![("v".into(), "4".into())],
        })
    }

    fn removed() -> BrowseEvent {
        BrowseEvent::Removed { service_type: "_macaudiobridge._udp".into(), instance_name: SERVICE.into() }
    }

    fn lan(port: u16) -> SocketAddr {
        SocketAddr::from((PHONE_LAN, port))
    }

    fn tailnet(port: u16) -> SocketAddr {
        SocketAddr::from((PHONE_TAILNET, port))
    }

    fn service() -> ReceiverTarget {
        ReceiverTarget::Service(SERVICE.into())
    }

    fn book() -> Vec<String> {
        vec![PHONE_TAILNET.to_string()]
    }

    /// A rig on a virtual clock: the runner's calls, recording every
    /// `set_target`.
    struct Rig {
        path: ReceiverPath,
        book: Vec<String>,
        session: Option<SocketAddr>,
        tailnet_usable: bool,
        set_targets: Vec<(f64, Option<SocketAddr>)>,
    }

    impl Rig {
        fn new() -> Self {
            Self { path: ReceiverPath::new(), book: book(), session: None, tailnet_usable: true, set_targets: Vec::new() }
        }

        fn inputs(&self) -> PathInputs<'_> {
            PathInputs { session_peer: self.session, tailnet_addresses: &self.book, tailnet_usable: self.tailnet_usable }
        }

        fn poll(&mut self, now: f64) {
            let inputs =
                PathInputs { session_peer: self.session, tailnet_addresses: &self.book, tailnet_usable: self.tailnet_usable };
            if let Some(address) = self.path.update(Some(&service()), &inputs, now) {
                self.set_targets.push((now, address));
            }
        }

        fn timeout(&mut self, now: f64) {
            let inputs =
                PathInputs { session_peer: self.session, tailnet_addresses: &self.book, tailnet_usable: self.tailnet_usable };
            let address = self.path.reconnect(Some(&service()), &inputs, now);
            self.set_targets.push((now, address));
        }

        fn targets(&self) -> Vec<Option<SocketAddr>> {
            self.set_targets.iter().map(|(_, a)| *a).collect()
        }
    }

    #[test]
    fn the_lan_is_preferred_and_the_tailnet_takes_over_after_a_timeout() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        assert_eq!(rig.targets(), vec![Some(lan(RECEIVER_PORT))]);
        assert_eq!(rig.path.path(), Some(&Path::Local));
        // Wi-Fi off on the phone: keepalives stop, the session comes back
        // over the tailnet, the browse keeps the stale record.
        rig.session = Some(tailnet(50_100));
        rig.timeout(3.0);
        assert_eq!(rig.targets().last(), Some(&Some(tailnet(RECEIVER_PORT))));
        assert_eq!(rig.path.path(), Some(&Path::Remote(PHONE_TAILNET.to_string())));
        for step in 0..500 {
            rig.poll(3.0 + f64::from(step) * 0.02);
        }
        rig.path.alive(13.0);
        assert_eq!(rig.set_targets.len(), 2, "stays on the tailnet while the LAN gives no evidence");
    }

    /// The phone runs Tailscale, this computer does not: its tailnet
    /// addresses (hello or session) are no path, so a LAN timeout retries
    /// the LAN instead of a WAN detour to an unroutable address.
    #[test]
    fn without_a_tailnet_here_the_phones_tailnet_addresses_are_no_path() {
        let mut rig = Rig::new();
        rig.tailnet_usable = false;
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        rig.timeout(3.0);
        rig.session = Some(tailnet(50_100));
        for step in 0..100 {
            rig.poll(3.0 + f64::from(step) * 0.1);
        }
        rig.timeout(14.0);
        assert_eq!(rig.targets(), vec![Some(lan(RECEIVER_PORT)); 3]);
        assert_eq!(rig.path.path(), Some(&Path::Local));
        assert!(rig.path.failover().is_some_and(|f| f.current() == Some(&Path::Local)));
    }

    /// Tailscale stops on this computer while the audio is on the tailnet
    /// (an explicit answer: not installed, or the CLI reports it stopped):
    /// the remote path goes away and the LAN takes over.
    #[test]
    fn tailscale_stopping_here_ends_the_tailnet_path() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        rig.timeout(3.0);
        assert_eq!(rig.path.path(), Some(&Path::Remote(PHONE_TAILNET.to_string())));
        rig.tailnet_usable = false;
        rig.poll(4.0);
        assert_eq!(rig.targets(), vec![Some(lan(RECEIVER_PORT)), Some(tailnet(RECEIVER_PORT)), Some(lan(RECEIVER_PORT))]);
        assert_eq!(rig.path.path(), Some(&Path::Local));
    }

    /// The Tailscale CLI fails one poll (timeout, hung CLI) while the audio
    /// is on the tailnet: no answer is not "stopped", the remote path stays.
    #[test]
    fn a_failed_tailscale_poll_keeps_the_tailnet_path() {
        let mut mode = InternetMode::new();
        mode.set_tailscale(TailscaleState::Running, None);
        let mut rig = Rig::new();
        rig.tailnet_usable = mode.tailscale_state().tailnet_usable();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        rig.timeout(3.0);
        assert_eq!(rig.path.path(), Some(&Path::Remote(PHONE_TAILNET.to_string())));
        mode.set_tailscale(TailscaleState::ProbeFailed, None);
        rig.tailnet_usable = mode.tailscale_state().tailnet_usable();
        rig.poll(4.0);
        rig.poll(8.0);
        assert_eq!(rig.targets(), vec![Some(lan(RECEIVER_PORT)), Some(tailnet(RECEIVER_PORT))]);
        assert_eq!(rig.path.path(), Some(&Path::Remote(PHONE_TAILNET.to_string())));
        // An explicit stop still ends it.
        mode.set_tailscale(TailscaleState::NotRunning("Stopped".into()), None);
        rig.tailnet_usable = mode.tailscale_state().tailnet_usable();
        rig.poll(9.0);
        assert_eq!(rig.targets().last(), Some(&Some(lan(RECEIVER_PORT))));
        assert_eq!(rig.path.path(), Some(&Path::Local));
    }

    #[test]
    fn a_lan_session_brings_the_lan_back_only_after_the_backoff() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        rig.session = Some(tailnet(50_100));
        rig.timeout(10.0);
        // Wi-Fi back 5 s later: the phone's control session is on the LAN
        // again, but the 10 s backoff since the failure has not passed.
        rig.session = Some(lan(50_002));
        rig.poll(15.0);
        assert_eq!(rig.targets().last(), Some(&Some(tailnet(RECEIVER_PORT))));
        rig.poll(19.9);
        assert_eq!(rig.set_targets.len(), 2);
        rig.poll(20.0);
        assert_eq!(rig.targets().last(), Some(&Some(lan(RECEIVER_PORT))));
        rig.path.alive(21.0);
        assert_eq!(rig.set_targets.len(), 3);
    }

    /// The LAN looks alive (browse and LAN control session) but its audio
    /// path is dead: every return to it times out. The returns back off
    /// (10, 20, 40, ... s, at most 300 s), so in ten minutes the socket
    /// moves a bounded number of times and the gaps grow.
    #[test]
    fn a_dead_lan_that_keeps_looking_alive_does_not_flap() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        let liveness_timeout = 3.0;
        let mut now = 0.0;
        let mut local_since = Some(0.0);
        while now < 600.0 {
            now += 0.5;
            rig.poll(now);
            match (rig.path.path(), local_since) {
                (Some(Path::Local), None) => local_since = Some(now),
                (Some(Path::Local), Some(since)) if now - since >= liveness_timeout => {
                    rig.timeout(now);
                    local_since = None;
                }
                (Some(Path::Remote(_)), _) => {
                    rig.path.alive(now);
                    local_since = None;
                }
                _ => {}
            }
        }
        let returns: Vec<f64> =
            rig.set_targets.iter().filter(|(_, a)| *a == Some(lan(RECEIVER_PORT))).map(|(t, _)| *t).collect();
        assert!(returns.len() <= 8, "returned to the dead LAN {} times: {returns:?}", returns.len());
        assert!(returns.len() >= 4, "the LAN is retried on evidence: {returns:?}");
        let gaps: Vec<f64> = returns.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.windows(2).all(|g| g[1] >= g[0] - 0.01), "the backoff must not shrink: {gaps:?}");
        assert!(gaps.last().is_some_and(|g| *g >= 160.0), "backs off to minutes: {gaps:?}");
    }

    #[test]
    fn the_receiver_reappearing_after_the_hold_brings_the_lan_back_at_once() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        rig.session = Some(tailnet(50_100));
        rig.timeout(3.0);
        rig.path.browse_event(removed());
        rig.poll(4.0);
        // Gone for longer than the hold: local unavailable.
        rig.poll(3.0 + ReceiverPath::LOCAL_LOSS_HOLD + 1.0);
        assert_eq!(rig.targets().last(), Some(&Some(tailnet(RECEIVER_PORT))));
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.poll(40.0);
        assert_eq!(rig.targets().last(), Some(&Some(lan(RECEIVER_PORT))), "announced again: fresh evidence");
    }

    #[test]
    fn with_both_paths_dead_every_timeout_tries_the_other_one() {
        let mut rig = Rig::new();
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.poll(0.0);
        let mut now = 0.0;
        for _ in 0..20 {
            now += 3.0;
            rig.poll(now);
            rig.timeout(now);
        }
        assert!(rig.targets().iter().all(Option::is_some), "never stops trying");
        // One move per timeout at most: bounded by the liveness timeout.
        assert_eq!(rig.set_targets.len(), 21);
    }

    #[test]
    fn a_tailnet_only_phone_is_streamed_to_over_the_tailnet_and_moves_to_the_lan_when_seen() {
        let mut rig = Rig::new();
        rig.session = Some(tailnet(50_100));
        rig.poll(0.0);
        assert_eq!(rig.targets(), vec![Some(tailnet(RECEIVER_PORT))]);
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.poll(1.0);
        assert_eq!(rig.targets(), vec![Some(tailnet(RECEIVER_PORT)), Some(lan(RECEIVER_PORT))]);
        // Later session moves do not move the audio.
        for step in 0..200 {
            rig.session = Some(if step % 2 == 0 { tailnet(50_101) } else { lan(50_201) });
            rig.poll(2.0 + f64::from(step) * 0.1);
        }
        assert_eq!(rig.set_targets.len(), 2);
    }

    /// Without tailnet addresses in the hello, the tailnet session's
    /// address is the remote path; it stays while that session is down.
    #[test]
    fn a_session_derived_tailnet_address_survives_the_session_closing() {
        let mut rig = Rig::new();
        rig.book.clear();
        rig.session = Some(tailnet(50_100));
        rig.poll(0.0);
        assert_eq!(rig.targets(), vec![Some(tailnet(RECEIVER_PORT))]);
        rig.session = None;
        for step in 1..100 {
            rig.poll(f64::from(step) * 0.1);
        }
        assert_eq!(rig.targets(), vec![Some(tailnet(RECEIVER_PORT))], "the address must not be dropped");
    }

    /// The PR #6 live case: control sessions alternating between the
    /// tailnet and the LAN, the browse re-resolving with varying address
    /// sets: the endpoint never moves.
    #[test]
    fn alternating_control_sessions_do_not_move_the_audio() {
        let mut rig = Rig::new();
        let link_local = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x20));
        rig.path.browse_event(resolved(vec![PHONE_LAN.into()]));
        rig.session = Some(lan(50_001));
        rig.poll(0.0);
        let mut now: f64 = 0.0;
        while now < 120.0 {
            now += 0.02;
            let phase = now % 12.1;
            rig.session = Some(if phase < 2.0 { tailnet(50_100) } else { lan(50_200) });
            if ((now * 50.0).round() as u64).is_multiple_of(250) {
                let sets: [Vec<IpAddr>; 3] =
                    [vec![PHONE_LAN.into()], vec![PHONE_TAILNET.into(), PHONE_LAN.into()], vec![PHONE_LAN.into(), link_local]];
                rig.path.browse_event(resolved(sets[(now as usize / 5) % 3].clone()));
            }
            rig.poll(now);
        }
        assert_eq!(rig.targets(), vec![Some(lan(RECEIVER_PORT))], "the endpoint moved");
    }

    #[test]
    fn a_link_local_session_is_the_local_address_with_its_scope() {
        let mut rig = Rig::new();
        let scoped = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x20), 50_001, 0, 7));
        rig.path.browse_event(resolved(vec![scoped.ip()]));
        rig.session = Some(scoped);
        rig.poll(0.0);
        let expected = SocketAddr::V6(SocketAddrV6::new(*match scoped.ip() {
            IpAddr::V6(ref v6) => v6,
            IpAddr::V4(_) => unreachable!(),
        }, RECEIVER_PORT, 0, 7));
        assert_eq!(rig.targets(), vec![Some(expected)]);
    }

    #[test]
    fn stopping_and_host_targets() {
        let mut path = ReceiverPath::new();
        path.browse_event(resolved(vec![PHONE_LAN.into()]));
        let inputs = PathInputs::default();
        assert_eq!(path.update(Some(&service()), &inputs, 0.0), Some(Some(lan(RECEIVER_PORT))));
        assert_eq!(path.update(None, &inputs, 1.0), Some(None));
        assert_eq!(path.update(None, &inputs, 2.0), None);
        let host = ReceiverTarget::Host(PHONE_TAILNET.to_string());
        assert_eq!(path.update(Some(&host), &inputs, 3.0), Some(Some(tailnet(RECEIVER_PORT))));
        assert_eq!(path.path(), None);
        assert_eq!(path.reconnect(Some(&host), &inputs, 6.0), Some(tailnet(RECEIVER_PORT)));
        let name = ReceiverTarget::Host("test-phone-1".into());
        assert_eq!(path.update(Some(&name), &inputs, 7.0), Some(None), "host names are not resolved");
        // A chosen port: a host on it, a port change reconnects, `None`
        // goes back to the receiver port.
        path.set_host_port(Some(50_123));
        assert_eq!(path.update(Some(&host), &inputs, 8.0), Some(Some(tailnet(50_123))));
        assert_eq!(path.update(Some(&host), &inputs, 9.0), None, "kept while nothing changes");
        path.set_host_port(Some(50_123));
        assert_eq!(path.update(Some(&host), &inputs, 10.0), None, "the same port is no change");
        path.set_host_port(None);
        assert_eq!(path.update(Some(&host), &inputs, 11.0), Some(Some(tailnet(RECEIVER_PORT))));
        // The rig's inputs helper compiles against the same type.
        let rig = Rig::new();
        assert_eq!(rig.inputs().tailnet_addresses, book().as_slice());
    }
}
