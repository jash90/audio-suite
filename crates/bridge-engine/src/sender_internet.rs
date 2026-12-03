//! Internet mode of the sender (Swift `SenderController+Internet.swift`):
//! streaming to a phone that is not on this computer's LAN, through
//! Tailscale. Pure state on the control thread.
//!
//! - The phone's hello carries its tailnet addresses; they are kept per
//!   receiver service (the tailnet book), which keeps that receiver a valid
//!   target while Bonjour cannot see it (`ReceiverSelection` remote
//!   reachable) and gives the path failover its remote candidates (see
//!   [`crate::receiver_path::ReceiverPath`]).
//! - The stream profile follows the address actually streamed to
//!   ([`InternetMode::decide_link`], Swift `updateProfile`): WAN for a
//!   tailnet or public address, a host name, or a phone on an expensive
//!   path (its hello or its keepalive flag); LAN otherwise and whenever
//!   nothing streams.
//! - `tailscale status --json` (see `crate::tailscale_monitor`) tells direct
//!   from relayed paths, gives this computer's own tailnet addresses for the
//!   status (the phone keeps them to reach this computer from outside the
//!   LAN) and turns a Tailscale peer name into addresses.
//!
//! Not ported: the tailnet book is not persisted across runs (a phone's
//! next hello fills it again), and the own addresses come only from the
//! Tailscale CLI (Swift reads the network interfaces first).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use bridge_core::StreamProfile;
use bridge_proto::control::PhoneHello;
use bridge_proto::quality::{decide_profile, StreamPath};
use bridge_proto::selection::ReceiverTarget;
use bridge_proto::tailscale::{TailscalePeer, TailscaleStatus};
use bridge_proto::trust::NetworkAddress;

use crate::sender_takeover::literal_addresses;

/// What the Tailscale CLI said (Swift `TailscaleMonitor.State`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TailscaleState {
    #[default]
    Unknown,
    /// No Tailscale CLI found.
    NotInstalled,
    /// Installed but not connected ("Stopped", "NeedsLogin", an error).
    NotRunning(String),
    Running,
    /// The CLI gave no answer (did not start, timed out, or held its
    /// output open): says nothing about Tailscale itself.
    /// [`InternetMode::set_tailscale`] keeps the last definite state, so
    /// one failed poll does not end a working tailnet stream.
    ProbeFailed,
}

impl TailscaleState {
    /// Whether this computer may reach tailnet addresses: not when the CLI
    /// is missing or says Tailscale is not connected. `Unknown` (no probe,
    /// or before its first poll) and a failed poll do not rule the tailnet
    /// out.
    pub fn tailnet_usable(&self) -> bool {
        !matches!(self, Self::NotInstalled | Self::NotRunning(_))
    }

    /// Whether this is an answer about Tailscale (not a failed poll).
    pub fn is_definite(&self) -> bool {
        !matches!(self, Self::ProbeFailed)
    }
}

/// Profile and path of the current stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamLink {
    pub profile: StreamProfile,
    pub path: StreamPath,
}

impl Default for StreamLink {
    fn default() -> Self {
        Self { profile: StreamProfile::Lan, path: StreamPath::Local }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InternetMode {
    /// Receiver service → the phone's tailnet addresses (Swift `tailnetBook`).
    tailnet_book: BTreeMap<String, Vec<String>>,
    /// Receiver service → its phone said its path is expensive.
    phone_expensive: BTreeMap<String, bool>,
    tailscale_state: TailscaleState,
    tailscale_status: Option<TailscaleStatus>,
    own_tailnet: Vec<String>,
    link: StreamLink,
}

impl InternetMode {
    pub fn new() -> Self {
        Self::default()
    }

    // MARK: - Phones

    /// Swift `recordPhoneHello`: stores the phone's tailnet addresses under
    /// its receiver name (forgetting the same addresses under an old name of
    /// the same phone) and its expensive-path flag. Returns whether the
    /// tailnet book changed.
    pub fn record_hello(&mut self, hello: &PhoneHello) -> bool {
        self.phone_expensive.insert(hello.receiver_service.clone(), hello.expensive_path.unwrap_or(false));
        let tailnet: Vec<&String> = hello
            .tailnet_addresses
            .iter()
            .flatten()
            .filter(|address| NetworkAddress::is_tailnet(address))
            .collect();
        let addresses = NetworkAddress::ordered(&tailnet);
        if addresses.is_empty() || self.tailnet_book.get(&hello.receiver_service) == Some(&addresses) {
            return false;
        }
        self.tailnet_book.retain(|name, known| {
            *name == hello.receiver_service || !known.iter().any(|address| addresses.contains(address))
        });
        self.tailnet_book.insert(hello.receiver_service.clone(), addresses);
        true
    }

    /// The tailnet addresses known for a receiver service.
    pub fn tailnet_addresses(&self, service: &str) -> &[String] {
        self.tailnet_book.get(service).map_or(&[], Vec::as_slice)
    }

    /// Receivers reachable over the tailnet (Swift `remoteReceivers`).
    pub fn remote_receivers(&self) -> BTreeSet<String> {
        self.tailnet_book.keys().cloned().collect()
    }

    /// The whole book (receiver service → tailnet addresses), to keep it
    /// across launches.
    pub fn book(&self) -> &BTreeMap<String, Vec<String>> {
        &self.tailnet_book
    }

    /// Adds a saved book: only tailnet addresses, and never over what a
    /// phone said this run. Returns whether the book changed.
    pub fn seed_book(&mut self, book: &BTreeMap<String, Vec<String>>) -> bool {
        let mut changed = false;
        for (service, addresses) in book {
            let tailnet: Vec<&String> = addresses.iter().filter(|a| NetworkAddress::is_tailnet(a)).collect();
            let addresses = NetworkAddress::ordered(&tailnet);
            if service.trim().is_empty() || addresses.is_empty() || self.tailnet_book.contains_key(service) {
                continue;
            }
            self.tailnet_book.insert(service.clone(), addresses);
            changed = true;
        }
        changed
    }

    /// Swift `forgetRemoteReceiver`; returns whether it was known.
    pub fn forget(&mut self, service: &str) -> bool {
        self.tailnet_book.remove(service).is_some()
    }

    /// The phone receiving on `service` said its path is expensive.
    pub fn is_expensive(&self, service: &str) -> bool {
        self.phone_expensive.get(service).copied().unwrap_or(false)
    }

    /// Swift `receiverName(for:)`: the receiver a Tailscale peer belongs to.
    pub fn receiver_name_for(&self, peer: &TailscalePeer) -> Option<&str> {
        self.tailnet_book
            .iter()
            .find(|(_, known)| known.iter().any(|address| peer.addresses.contains(address)))
            .map(|(name, _)| name.as_str())
    }

    // MARK: - Tailscale

    /// A poll result. Returns whether this computer's own tailnet addresses
    /// changed (the status reports them, so every phone must hear).
    pub fn set_tailscale(&mut self, state: TailscaleState, status: Option<TailscaleStatus>) -> bool {
        if !state.is_definite() {
            // A failed poll: keep the last definite state and status until
            // the CLI answers again.
            return false;
        }
        self.tailscale_state = state;
        let own = status.as_ref().map(|s| s.self_addresses.clone()).unwrap_or_default();
        self.tailscale_status = status;
        if own == self.own_tailnet {
            return false;
        }
        self.own_tailnet = own;
        true
    }

    pub fn tailscale_state(&self) -> &TailscaleState {
        &self.tailscale_state
    }

    pub fn tailscale_status(&self) -> Option<&TailscaleStatus> {
        self.tailscale_status.as_ref()
    }

    /// This computer's tailnet addresses (IPv4 first; empty without Tailscale).
    pub fn own_tailnet_addresses(&self) -> &[String] {
        &self.own_tailnet
    }

    /// Swift `addresses(forHost:)`: the tailnet addresses a chosen host
    /// stands for (an IP literal, or a Tailscale peer's name).
    pub fn addresses_for_host(&self, host: &str) -> Vec<String> {
        if let Some(literal) = literal_addresses(host) {
            return literal;
        }
        let lowered = host.to_lowercase();
        self.tailscale_status
            .iter()
            .flat_map(|status| status.peers.iter())
            .filter(|peer| peer.name.to_lowercase() == lowered || peer.dns_name.to_lowercase() == lowered)
            .flat_map(|peer| peer.addresses.iter().cloned())
            .collect()
    }

    // MARK: - Profile and path

    pub fn link(&self) -> StreamLink {
        self.link
    }

    /// Returns whether the link changed.
    pub fn set_link(&mut self, link: StreamLink) -> bool {
        if link == self.link {
            return false;
        }
        self.link = link;
        true
    }

    /// Swift `updateProfile`: the profile and path for streaming to
    /// `address` (the socket's remote address) on behalf of `target`.
    /// `keepalive_expensive`: the receiver's keepalives carry the
    /// expensive-path flag.
    pub fn decide_link(
        &self,
        streaming: bool,
        address: Option<SocketAddr>,
        target: Option<&ReceiverTarget>,
        keepalive_expensive: bool,
    ) -> StreamLink {
        let mut kind = address.map(|a| NetworkAddress::kind_of(a.ip()));
        let mut host_name = false;
        if let Some(ReceiverTarget::Host(host)) = target {
            if let Some(literal) = NetworkAddress::kind(host) {
                kind = Some(literal);
            } else if kind.is_none() {
                host_name = true;
            }
        }
        let receiver_expensive = match target {
            Some(ReceiverTarget::Service(name)) => self.is_expensive(name),
            _ => false,
        };
        let profile = if streaming {
            decide_profile(kind, host_name, keepalive_expensive || receiver_expensive)
        } else {
            StreamProfile::Lan
        };
        let peer_path = address
            .and_then(|a| self.tailscale_status.as_ref()?.peer_owning(&a.ip().to_string()).map(TailscalePeer::path));
        let kind = kind.or(host_name.then_some(bridge_proto::trust::NetworkAddressKind::Tailnet));
        StreamLink { profile, path: StreamPath::classify(kind, peer_path) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    const PHONE_TAILNET: &str = "100.64.0.20";

    #[test]
    fn only_a_missing_or_stopped_tailscale_rules_the_tailnet_out() {
        assert!(TailscaleState::Unknown.tailnet_usable());
        assert!(TailscaleState::Running.tailnet_usable());
        assert!(!TailscaleState::NotInstalled.tailnet_usable());
        assert!(!TailscaleState::NotRunning("Stopped".into()).tailnet_usable());
        assert!(TailscaleState::ProbeFailed.tailnet_usable());
    }
    const PHONE_TAILNET_V6: &str = "fd7a:115c:a1e0::20";

    fn hello(service: &str, tailnet: &[&str], expensive: Option<bool>) -> PhoneHello {
        let mut hello = PhoneHello::new("P1", "Phone", service);
        hello.tailnet_addresses = Some(tailnet.iter().map(|s| s.to_string()).collect());
        hello.expensive_path = expensive;
        hello
    }

    #[test]
    fn a_seeded_book_never_overrides_what_a_phone_said() {
        let mut mode = InternetMode::new();
        mode.record_hello(&hello("iPhone A", &["100.64.0.5"], None));
        let saved = BTreeMap::from([
            ("iPhone A".to_owned(), vec!["100.64.0.9".to_owned()]),
            ("iPhone B".to_owned(), vec!["192.0.2.1".to_owned()]),
            ("iPhone C".to_owned(), vec!["100.64.0.7".to_owned()]),
        ]);
        assert!(mode.seed_book(&saved));
        assert_eq!(mode.tailnet_addresses("iPhone A"), ["100.64.0.5".to_owned()]);
        assert!(mode.tailnet_addresses("iPhone B").is_empty(), "no tailnet address");
        assert_eq!(mode.book().keys().collect::<Vec<_>>(), ["iPhone A", "iPhone C"]);
        assert!(!mode.seed_book(&saved), "nothing new");
    }

    fn at(ip: &str) -> Option<SocketAddr> {
        Some(SocketAddr::new(ip.parse::<IpAddr>().unwrap(), 49_000))
    }

    #[test]
    fn the_book_keeps_tailnet_addresses_per_receiver_and_moves_them_on_a_rename() {
        let mut mode = InternetMode::new();
        // Only tailnet addresses count, IPv4 first.
        assert!(mode.record_hello(&hello("Phone A", &[PHONE_TAILNET_V6, "10.0.0.20", PHONE_TAILNET], None)));
        assert_eq!(mode.tailnet_addresses("Phone A"), [PHONE_TAILNET, PHONE_TAILNET_V6]);
        assert!(!mode.record_hello(&hello("Phone A", &[PHONE_TAILNET, PHONE_TAILNET_V6], None)), "unchanged");
        assert!(!mode.record_hello(&hello("Phone A", &["10.0.0.20"], None)), "nothing tailnet: kept");
        assert_eq!(mode.tailnet_addresses("Phone A").len(), 2);
        // The same phone renamed its receiver.
        assert!(mode.record_hello(&hello("Phone A (2)", &[PHONE_TAILNET], None)));
        assert_eq!(mode.remote_receivers().into_iter().collect::<Vec<_>>(), vec!["Phone A (2)".to_string()]);
        assert!(mode.forget("Phone A (2)"));
        assert!(mode.remote_receivers().is_empty());
    }

    #[test]
    fn the_profile_follows_the_address_and_the_expensive_flags() {
        let mut mode = InternetMode::new();
        let service = ReceiverTarget::Service("Phone A".into());
        let lan = at("10.0.0.20");
        let link = mode.decide_link(true, lan, Some(&service), false);
        assert_eq!(link, StreamLink { profile: StreamProfile::Lan, path: StreamPath::Local });
        let link = mode.decide_link(true, at(PHONE_TAILNET), Some(&service), false);
        assert_eq!(link, StreamLink { profile: StreamProfile::Wan, path: StreamPath::Tailscale });
        let link = mode.decide_link(true, at("203.0.113.9"), Some(&service), false);
        assert_eq!(link, StreamLink { profile: StreamProfile::Wan, path: StreamPath::Internet });
        // Keepalive flag, then the hello's flag.
        assert_eq!(mode.decide_link(true, lan, Some(&service), true).profile, StreamProfile::Wan);
        mode.record_hello(&hello("Phone A", &[], Some(true)));
        assert_eq!(mode.decide_link(true, lan, Some(&service), false).profile, StreamProfile::Wan);
        // Not streaming: always LAN.
        assert_eq!(mode.decide_link(false, at(PHONE_TAILNET), Some(&service), true).profile, StreamProfile::Lan);
        // A host name (no address yet) is treated as the tailnet.
        let host = ReceiverTarget::Host("test-phone-1".into());
        let link = mode.decide_link(true, None, Some(&host), false);
        assert_eq!(link, StreamLink { profile: StreamProfile::Wan, path: StreamPath::Tailscale });
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 49_000));
        assert_eq!(mode.decide_link(true, Some(loopback), Some(&service), false).path, StreamPath::Local);
    }

    #[test]
    fn tailscale_status_gives_own_addresses_relay_paths_and_peer_names() {
        let json = format!(
            r#"{{"BackendState":"Running",
                "Self":{{"DNSName":"test-mac.tailabc123.ts.net.","TailscaleIPs":["fd7a:115c:a1e0::1","100.64.0.1"]}},
                "Peer":{{"k1":{{"ID":"n1","DNSName":"test-phone-1.tailabc123.ts.net.","OS":"iOS",
                    "TailscaleIPs":["{PHONE_TAILNET}","{PHONE_TAILNET_V6}"],"Online":true,"Active":true,
                    "CurAddr":"","Relay":"dr1"}}}}}}"#
        );
        let status = TailscaleStatus::parse(json.as_bytes()).unwrap();
        let mut mode = InternetMode::new();
        assert!(mode.set_tailscale(TailscaleState::Running, Some(status.clone())));
        assert_eq!(mode.own_tailnet_addresses(), ["100.64.0.1", "fd7a:115c:a1e0::1"]);
        assert!(!mode.set_tailscale(TailscaleState::Running, Some(status)), "same addresses");
        let service = ReceiverTarget::Service("Phone A".into());
        let link = mode.decide_link(true, at(PHONE_TAILNET), Some(&service), false);
        assert_eq!(link.path, StreamPath::TailscaleRelay);
        assert_eq!(mode.addresses_for_host("TEST-PHONE-1"), [PHONE_TAILNET, PHONE_TAILNET_V6]);
        assert_eq!(mode.addresses_for_host("100.64.0.99"), ["100.64.0.99"]);
        mode.record_hello(&hello("Phone A", &[PHONE_TAILNET], None));
        let peer = mode.tailscale_status().unwrap().peers[0].clone();
        assert_eq!(mode.receiver_name_for(&peer), Some("Phone A"));
        // A failed poll is no answer: the last definite state and status stay.
        assert!(!mode.set_tailscale(TailscaleState::ProbeFailed, None));
        assert_eq!(mode.tailscale_state(), &TailscaleState::Running);
        assert_eq!(mode.own_tailnet_addresses(), ["100.64.0.1", "fd7a:115c:a1e0::1"]);
        assert!(mode.tailscale_status().is_some());
        assert!(mode.set_tailscale(TailscaleState::NotRunning("Stopped".into()), None));
        assert!(mode.own_tailnet_addresses().is_empty());
    }
}
