//! Which address the sender's audio goes to (port of the endpoint choice
//! in the Swift Mac sender's `UDPSender` / `SenderController`).
//!
//! Inputs: the `_macaudiobridge._udp` browse results, the stream target and
//! the peer address of the phone's control session. Output: when (and to
//! what) the runner must call `UdpSender::set_target`.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use bridge_proto::selection::{ReceiverService, ReceiverTarget};
use bridge_proto::trust::{NetworkAddress, NetworkAddressKind};
use discovery::BrowseEvent;

use crate::udp_sender::with_port;

#[derive(Clone, Debug, PartialEq)]
struct ReceiverEntry {
    addresses: Vec<IpAddr>,
    port: u16,
}

#[derive(Default)]
pub struct ReceiverEndpoint {
    /// Visible receivers by service name.
    receivers: BTreeMap<String, ReceiverEntry>,
    /// The stream target the address belongs to.
    target: Option<ReceiverTarget>,
    /// The address the UDP sender is pointed at.
    current: Option<SocketAddr>,
    /// Addresses of this target that timed out (liveness Reconnect).
    failed: Vec<SocketAddr>,
    /// Leave tailnet addresses out (the local path of [`ReceiverPath`]:
    /// the tailnet is its remote path).
    ///
    /// [`ReceiverPath`]: crate::receiver_path::ReceiverPath
    local_only: bool,
}

impl ReceiverEndpoint {
    pub fn new() -> Self {
        Self::default()
    }

    /// Only LAN, loopback and other addresses, never the tailnet.
    pub fn local_only() -> Self {
        Self { local_only: true, ..Self::default() }
    }

    /// Forgets the chosen address and the timed-out ones: the next
    /// [`Self::update`] resolves afresh, as for a new target.
    pub fn restart(&mut self) {
        self.target = None;
        self.current = None;
        self.failed.clear();
    }

    /// The browsed port of `name` (`None`: not browsed).
    pub fn port_of(&self, name: &str) -> Option<u16> {
        self.receivers.get(name).map(|e| e.port)
    }

    /// Whether `name` is browsed with an address usable from here (not
    /// link-local; not the tailnet when local-only).
    pub fn has_usable_address(&self, name: &str) -> bool {
        self.receivers.get(name).is_some_and(|e| {
            e.addresses.iter().any(|ip| !is_link_local(ip) && (!self.local_only || kind_rank(*ip) != TAILNET_RANK))
        })
    }

    /// The address the UDP sender is pointed at.
    pub fn current(&self) -> Option<SocketAddr> {
        self.current
    }

    /// Visible receiver names.
    pub fn names(&self) -> Vec<String> {
        self.receivers.keys().cloned().collect()
    }

    /// Returns whether the set of visible names changed.
    pub fn browse_event(&mut self, event: BrowseEvent) -> bool {
        match event {
            BrowseEvent::Resolved(instance) => {
                let version = instance.txt.iter().find(|(k, _)| k == ReceiverService::VERSION_KEY).map(|(_, v)| v.as_str());
                if !ReceiverService::is_compatible(version) {
                    return self.receivers.remove(&instance.instance_name).is_some();
                }
                let entry = ReceiverEntry { addresses: instance.addresses, port: instance.port };
                self.receivers.insert(instance.instance_name, entry).is_none()
            }
            BrowseEvent::Removed { instance_name, .. } => self.receivers.remove(&instance_name).is_some(),
        }
    }

    /// The receiver's addresses for `target` in preference order, `peer`
    /// being the address of the phone's control session for that service.
    ///
    /// Swift streams to the Bonjour service itself (the LAN path) and uses
    /// a tailnet address only as a failover (`PathFailover`: local
    /// preferred whenever it works); it never moves the audio with the
    /// control session. So the address kind decides first: LAN before other
    /// before tailnet. Within a kind the session's address comes first (the
    /// phone just reached this Mac from it; a multi-homed receiver may
    /// browse with an address unreachable from here, and only the session's
    /// link-local IPv6 address carries a scope id), then the browsed ones,
    /// IPv4 before IPv6. The port is the browsed one.
    fn candidates(&self, target: Option<&ReceiverTarget>, peer: Option<SocketAddr>) -> Vec<SocketAddr> {
        let Some(ReceiverTarget::Service(name)) = target else {
            return Vec::new();
        };
        let entry = self.receivers.get(name);
        let port = entry.map_or(ReceiverService::PREFERRED_PORT, |e| e.port);
        // `with_port` keeps the scope of a link-local IPv6 session.
        let session = peer.map(|p| (with_port(p, port), 0u8));
        let browsed = entry
            .into_iter()
            .flat_map(|e| e.addresses.iter())
            .filter(|ip| !is_link_local(ip))
            .map(|ip| (SocketAddr::new(*ip, port), 1u8));
        let mut list: Vec<(SocketAddr, u8)> = session.into_iter().chain(browsed).collect();
        // Stable: equal keys keep the browse order.
        list.sort_by_key(|(address, source)| (kind_rank(address.ip()), *source, u8::from(address.is_ipv6())));
        let mut addresses: Vec<SocketAddr> = Vec::new();
        for (address, _) in list {
            if self.local_only && kind_rank(address.ip()) == TAILNET_RANK {
                continue;
            }
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        addresses
    }

    /// The best address that has not timed out for this target (the best
    /// one when all have).
    pub fn resolve(&self, target: Option<&ReceiverTarget>, peer: Option<SocketAddr>) -> Option<SocketAddr> {
        let candidates = self.candidates(target, peer);
        candidates.iter().find(|a| !self.failed.contains(a)).or(candidates.first()).copied()
    }

    /// Called on every control poll. `Some(address)`: point the UDP sender
    /// at `address` (`None`: stop sending).
    ///
    /// Like Swift's `UDPSender.setTarget`, the address is chosen when the
    /// target changes (a stop included) and then kept: only the liveness
    /// check ([`Self::reconnect`]) picks another. Two exceptions: a target
    /// without an address yet takes the first one that appears, and a
    /// tailnet address is left once for a LAN one that has not timed out
    /// (Swift's failover moves back to the local path when it is announced
    /// again). Neither can go back and forth.
    pub fn update(&mut self, target: Option<&ReceiverTarget>, peer: Option<SocketAddr>) -> Option<Option<SocketAddr>> {
        if target != self.target.as_ref() {
            self.target = target.cloned();
            self.failed.clear();
            let previous = self.current;
            self.current = self.resolve(target, peer);
            // A fresh connection even to the same address; nothing to stop
            // when nothing was sent.
            return (self.current.is_some() || previous.is_some()).then_some(self.current);
        }
        let best = self.resolve(target, peer)?;
        let take = match self.current {
            None => true,
            Some(current) => {
                kind_rank(current.ip()) == TAILNET_RANK
                    && kind_rank(best.ip()) == LAN_RANK
                    && !self.failed.contains(&best)
            }
        };
        if take {
            self.current = Some(best);
            return Some(self.current);
        }
        None
    }

    /// The liveness check said Reconnect: the current address timed out.
    /// Picks the best address that has not (Swift `PathFailover.pathFailed`
    /// moves to the next candidate); when all have, starts again from the
    /// best one. Always a fresh connection, even to the same address.
    pub fn reconnect(&mut self, target: Option<&ReceiverTarget>, peer: Option<SocketAddr>) -> Option<SocketAddr> {
        if let Some(current) = self.current {
            if !self.failed.contains(&current) {
                self.failed.push(current);
            }
        }
        let candidates = self.candidates(target, peer);
        if candidates.iter().all(|a| self.failed.contains(a)) {
            self.failed.clear();
        }
        self.current = self.resolve(target, peer);
        self.current
    }
}

const LAN_RANK: u8 = 0;
const TAILNET_RANK: u8 = 2;

/// LAN (and loopback) first, then anything else, the tailnet last.
fn kind_rank(ip: IpAddr) -> u8 {
    match NetworkAddress::kind_of(ip) {
        NetworkAddressKind::Loopback | NetworkAddressKind::Lan => LAN_RANK,
        NetworkAddressKind::Other => 1,
        NetworkAddressKind::Tailnet => TAILNET_RANK,
    }
}

/// fe80::/10: unusable as browsed (no scope id).
fn is_link_local(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};

    use bridge_proto::control::{ControlMessage, PhoneHello};
    use bridge_proto::quality::StreamQuality;
    use discovery::ServiceInstance;

    use crate::sender_control::{SenderCommand, SenderController, SenderIdentity, SessionId};

    const SERVICE: &str = "Test Phone K7Q2";
    const RECEIVER_PORT: u16 = 49_000;
    /// The phone's LAN address and its Tailscale address (placeholders).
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

    fn lan(port: u16) -> SocketAddr {
        SocketAddr::from((PHONE_LAN, port))
    }

    fn tailnet(port: u16) -> SocketAddr {
        SocketAddr::from((PHONE_TAILNET, port))
    }

    fn service() -> ReceiverTarget {
        ReceiverTarget::Service(SERVICE.into())
    }

    /// The control side of the live test: the real controller with phone
    /// sessions opened and closed the way the runner does.
    struct Rig {
        controller: SenderController,
        endpoint: ReceiverEndpoint,
        next_session: SessionId,
        /// Every `set_target` the runner would have made.
        set_targets: Vec<Option<SocketAddr>>,
    }

    impl Rig {
        fn new() -> Self {
            let identity =
                SenderIdentity { source_id: "SRC-TEST".into(), name: "Test Mac (1)".into(), output_device_name: None };
            Self {
                controller: SenderController::new(identity, None, StreamQuality::Opus96, 0.0),
                endpoint: ReceiverEndpoint::new(),
                next_session: 1,
                set_targets: Vec::new(),
            }
        }

        fn browse(&mut self, event: BrowseEvent, now: f64) {
            if self.endpoint.browse_event(event) {
                let names = self.endpoint.names();
                self.controller.receivers_changed(&names, now);
            }
        }

        /// A phone session from `peer` that says hello (closing the
        /// phone's older session, as `SenderController::handle` asks).
        fn hello_from(&mut self, peer: SocketAddr, now: f64) -> SessionId {
            let id = self.next_session;
            self.next_session += 1;
            self.controller.session_opened(id, peer);
            let hello = PhoneHello::new("PHONE-1", "test-phone-1", SERVICE);
            for command in self.controller.handle(id, ControlMessage::Hello(hello), now) {
                if let SenderCommand::Close(stale) = command {
                    self.controller.session_closed(stale, now);
                }
            }
            id
        }

        fn poll(&mut self) {
            let target = self.controller.stream_target().cloned();
            let peer = match &target {
                Some(ReceiverTarget::Service(name)) => self.controller.peer_for_service(name),
                _ => None,
            };
            if let Some(address) = self.endpoint.update(target.as_ref(), peer) {
                self.set_targets.push(address);
            }
        }
    }

    /// Replays the live test of 2026-12-01 from 23:37:25 on a virtual
    /// clock (20 ms control polls): the phone's control session came back
    /// alternately from its Tailscale address (for ~2 s) and its LAN address
    /// (for ~10 s), each hello closing the other session, while the browse
    /// kept re-resolving the receiver with varying address sets and the
    /// keepalives never stopped. The endpoint must not move.
    #[test]
    fn alternating_control_sessions_do_not_move_the_audio_endpoint() {
        let mut rig = Rig::new();
        let link_local = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x20));
        rig.browse(resolved(vec![PHONE_LAN.into()]), 0.0);
        let first = rig.hello_from(lan(50_001), 0.0);
        rig.controller.handle(first, ControlMessage::Connect, 0.0);
        rig.poll();
        assert_eq!(rig.set_targets, vec![Some(lan(RECEIVER_PORT))]);

        let mut now = 0.0;
        let mut cycle_start = 1.0;
        while now < 120.0 {
            now += 0.02;
            if now >= cycle_start {
                // The tailnet session; the LAN one comes back 2 s later.
                rig.hello_from(tailnet(50_100), now);
                cycle_start += 12.1;
            }
            if (now - (cycle_start - 12.1) - 2.0).abs() < 0.01 {
                rig.hello_from(lan(50_200), now);
            }
            // mdns-sd re-resolves now and then with other address sets.
            if ((now * 50.0).round() as u64).is_multiple_of(250) {
                let sets: [Vec<IpAddr>; 3] = [
                    vec![PHONE_LAN.into()],
                    vec![PHONE_TAILNET.into(), PHONE_LAN.into()],
                    vec![PHONE_LAN.into(), link_local],
                ];
                rig.browse(resolved(sets[(now as usize / 5) % 3].clone()), now);
            }
            rig.poll();
        }
        assert_eq!(rig.controller.phones().len(), 1);
        assert_eq!(rig.set_targets, vec![Some(lan(RECEIVER_PORT))], "the endpoint moved");
        assert_eq!(rig.endpoint.current(), Some(lan(RECEIVER_PORT)));
    }

    #[test]
    fn the_browsed_lan_address_beats_a_tailnet_session_at_the_first_resolve() {
        let mut rig = Rig::new();
        rig.browse(resolved(vec![PHONE_TAILNET.into(), PHONE_LAN.into()]), 0.0);
        let id = rig.hello_from(tailnet(50_100), 0.0);
        rig.controller.handle(id, ControlMessage::Connect, 0.0);
        rig.poll();
        assert_eq!(rig.set_targets, vec![Some(lan(RECEIVER_PORT))]);
    }

    /// Before the browse has an address the only candidate is the session;
    /// a tailnet one is used, then left once for the LAN when the browse
    /// resolves (Swift `PathFailover`: local preferred whenever it works),
    /// and never re-entered on later session moves.
    #[test]
    fn a_tailnet_pick_moves_to_the_lan_once_and_stays_there() {
        let mut rig = Rig::new();
        rig.browse(resolved(Vec::new()), 0.0);
        let id = rig.hello_from(tailnet(50_100), 0.0);
        rig.controller.handle(id, ControlMessage::Connect, 0.0);
        rig.poll();
        assert_eq!(rig.set_targets, vec![Some(tailnet(RECEIVER_PORT))]);
        rig.browse(resolved(vec![PHONE_LAN.into()]), 1.0);
        rig.poll();
        rig.hello_from(tailnet(50_101), 2.0);
        rig.poll();
        rig.browse(resolved(vec![PHONE_TAILNET.into(), PHONE_LAN.into()]), 3.0);
        rig.poll();
        assert_eq!(rig.set_targets, vec![Some(tailnet(RECEIVER_PORT)), Some(lan(RECEIVER_PORT))]);
    }

    /// Bonjour often resolves an iPhone to `fe80::…` only; browsed
    /// link-local addresses carry no scope, so the session's scoped one is
    /// used, with the browsed port.
    #[test]
    fn a_link_local_session_is_used_when_the_browse_has_only_link_local() {
        let mut rig = Rig::new();
        let scoped = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x20), 50_001, 0, 7));
        rig.browse(resolved(vec![scoped.ip()]), 0.0);
        let id = rig.hello_from(scoped, 0.0);
        rig.controller.handle(id, ControlMessage::Connect, 0.0);
        rig.poll();
        let expected = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x20), RECEIVER_PORT, 0, 7));
        assert_eq!(rig.set_targets, vec![Some(expected)]);
    }

    #[test]
    fn stopping_clears_the_target_and_a_new_run_resolves_again() {
        let mut rig = Rig::new();
        rig.browse(resolved(vec![PHONE_LAN.into()]), 0.0);
        let id = rig.hello_from(lan(50_001), 0.0);
        rig.controller.handle(id, ControlMessage::Connect, 0.0);
        rig.poll();
        rig.controller.handle(id, ControlMessage::Disconnect, 1.0);
        rig.poll();
        rig.poll();
        assert_eq!(rig.set_targets, vec![Some(lan(RECEIVER_PORT)), None]);
        rig.controller.handle(id, ControlMessage::Connect, 2.0);
        rig.poll();
        assert_eq!(rig.set_targets.last(), Some(&Some(lan(RECEIVER_PORT))));
        assert_eq!(rig.set_targets.len(), 3);
    }

    #[test]
    fn an_unresolved_target_is_pointed_as_soon_as_an_address_appears() {
        let mut endpoint = ReceiverEndpoint::new();
        endpoint.browse_event(resolved(Vec::new()));
        assert_eq!(endpoint.update(Some(&service()), None), None);
        endpoint.browse_event(resolved(vec![PHONE_LAN.into()]));
        assert_eq!(endpoint.update(Some(&service()), None), Some(Some(lan(RECEIVER_PORT))));
        assert_eq!(endpoint.update(Some(&service()), None), None);
    }

    /// A multi-homed receiver browsed with two LAN addresses, the first
    /// unreachable from here: the phone's session proves the other one.
    #[test]
    fn a_lan_session_beats_another_browsed_lan_address() {
        let mut endpoint = ReceiverEndpoint::new();
        let unreachable = Ipv4Addr::new(10, 0, 0, 5);
        endpoint.browse_event(resolved(vec![unreachable.into(), PHONE_LAN.into()]));
        assert_eq!(endpoint.update(Some(&service()), Some(lan(50_001))), Some(Some(lan(RECEIVER_PORT))));
    }

    /// Without a session, the first browsed address is tried; when it times
    /// out the next one is, not the same one again.
    #[test]
    fn a_reconnect_skips_the_address_that_timed_out() {
        let mut endpoint = ReceiverEndpoint::new();
        let unreachable = Ipv4Addr::new(10, 0, 0, 5);
        endpoint.browse_event(resolved(vec![unreachable.into(), PHONE_LAN.into()]));
        assert_eq!(endpoint.update(Some(&service()), None), Some(Some(SocketAddr::from((unreachable, RECEIVER_PORT)))));
        assert_eq!(endpoint.reconnect(Some(&service()), None), Some(lan(RECEIVER_PORT)));
        assert_eq!(endpoint.update(Some(&service()), None), None);
    }

    /// A stale browsed LAN record (mDNS TTLs run for an hour) and a phone
    /// now on the tailnet: after the timeout the tailnet session is used,
    /// and the one-way move to the LAN does not return to the dead record.
    /// With everything failed, the candidates are tried again from the top.
    #[test]
    fn a_dead_browsed_lan_address_gives_way_to_the_tailnet_session() {
        let mut endpoint = ReceiverEndpoint::new();
        endpoint.browse_event(resolved(vec![PHONE_LAN.into()]));
        let peer = Some(tailnet(50_100));
        assert_eq!(endpoint.update(Some(&service()), peer), Some(Some(lan(RECEIVER_PORT))));
        assert_eq!(endpoint.reconnect(Some(&service()), peer), Some(tailnet(RECEIVER_PORT)));
        for _ in 0..10 {
            assert_eq!(endpoint.update(Some(&service()), peer), None);
        }
        assert_eq!(endpoint.reconnect(Some(&service()), peer), Some(lan(RECEIVER_PORT)));
    }

    #[test]
    fn a_liveness_reconnect_resolves_again_and_prefers_the_lan() {
        let mut endpoint = ReceiverEndpoint::new();
        endpoint.browse_event(resolved(vec![PHONE_LAN.into()]));
        assert_eq!(endpoint.update(Some(&service()), Some(tailnet(50_100))), Some(Some(lan(RECEIVER_PORT))));
        // The phone moved to another LAN address.
        let moved = Ipv4Addr::new(10, 0, 0, 21);
        endpoint.browse_event(resolved(vec![PHONE_TAILNET.into(), moved.into()]));
        assert_eq!(endpoint.update(Some(&service()), Some(tailnet(50_100))), None, "kept while alive");
        let address = endpoint.reconnect(Some(&service()), Some(tailnet(50_100)));
        assert_eq!(address, Some(SocketAddr::from((moved, RECEIVER_PORT))));
        assert_eq!(endpoint.current(), address);
    }
}
