//! Tailnet peers for the "Manual address" picker, read from the local
//! `tailscale status --json` (the Tailscale monitor already polls it,
//! read-only). Nothing here talks to Tailscale: it maps a parsed
//! [`TailscaleStatus`] to what the window lists.
//!
//! A pick fills the manual address with the peer's Tailscale IP address, not
//! its MagicDNS name: the sender does not resolve names, so
//! [`crate::settings::parse_manual_address`] (unchanged) would refuse one.
//! The MagicDNS name is shown next to the address. A typed name is looked
//! up the same way, in the peer list ([`resolve_tailnet_name`]): no DNS
//! query, so nothing blocks and only tailnet devices match.

use std::net::{IpAddr, SocketAddr};

use bridge_proto::tailscale::{TailscalePeer, TailscaleStatus};
use serde::Serialize;

use crate::settings::parse_manual_address;

/// One tailnet peer in the picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    /// Short name ("peer-a").
    pub name: String,
    /// Full MagicDNS name without the trailing dot (empty: MagicDNS is off).
    pub dns_name: String,
    /// What a pick puts in the manual address: the peer's tailnet IP
    /// (IPv4 first).
    pub address: String,
    pub online: bool,
}

fn usable_address(peer: &TailscalePeer) -> Option<&str> {
    let valid = |a: &&String| a.parse::<IpAddr>().is_ok();
    let ipv4 = peer.addresses.iter().filter(valid).find(|a| a.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv4()));
    ipv4.or_else(|| peer.addresses.iter().find(valid)).map(String::as_str)
}

/// The peers worth listing: those with an address to stream to, online
/// first, then by name. Empty unless Tailscale is running.
pub fn peer_views(status: Option<&TailscaleStatus>) -> Vec<PeerView> {
    let Some(status) = status.filter(|s| s.is_running()) else { return Vec::new() };
    let mut peers: Vec<PeerView> = status
        .peers
        .iter()
        .filter_map(|peer| {
            Some(PeerView {
                name: peer.name.clone(),
                dns_name: peer.dns_name.clone(),
                address: usable_address(peer)?.to_owned(),
                online: peer.online,
            })
        })
        .collect();
    peers.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    peers
}

/// Splits a typed `name[:port]` (no IP literal) into the lowercased name
/// without a trailing dot and the port text.
fn host_and_port(text: &str) -> (String, Option<&str>) {
    let text = text.trim();
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (host, Some(port)),
        _ => (text, None),
    };
    (host.trim_end_matches('.').to_lowercase(), port)
}

/// A typed host name rather than an address: letters, digits, dots and
/// dashes with at least one letter.
pub fn looks_like_name(text: &str) -> bool {
    let (host, _) = host_and_port(text);
    !host.is_empty()
        && host.chars().any(|c| c.is_ascii_alphabetic())
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// A typed tailnet name (the short name or the MagicDNS name, any case,
/// with an optional `:port`) as that peer's address, checked like a typed
/// address. `None`: no peer has that name.
pub fn resolve_tailnet_name(text: &str, peers: &[PeerView]) -> Option<Result<SocketAddr, String>> {
    let (host, port) = host_and_port(text);
    if host.is_empty() {
        return None;
    }
    let peer = peers
        .iter()
        .find(|p| p.name.to_lowercase() == host || (!p.dns_name.is_empty() && p.dns_name.to_lowercase() == host))?;
    let address = match port {
        Some(port) if peer.address.contains(':') => format!("[{}]:{port}", peer.address),
        Some(port) => format!("{}:{port}", peer.address),
        None => peer.address.clone(),
    };
    Some(parse_manual_address(&address))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake tailnet: invented names, documentation / fake CGNAT addresses.
    const STATUS: &str = r#"{
        "BackendState": "Running",
        "Self": {"DNSName": "test-mac.tailnet-example.ts.net.", "HostName": "test-mac", "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"]},
        "Peer": {
            "nodekey:aaaa": {"ID": "n1", "HostName": "zeta-laptop", "DNSName": "zeta-laptop.tailnet-example.ts.net.", "OS": "linux",
                "TailscaleIPs": ["100.64.0.30", "fd7a:115c:a1e0::30"], "Online": false},
            "nodekey:bbbb": {"ID": "n2", "HostName": "iPhone", "DNSName": "peer-b.tailnet-example.ts.net.", "OS": "iOS",
                "TailscaleIPs": ["fd7a:115c:a1e0::20", "100.64.0.20"], "Online": true, "Active": true, "CurAddr": "192.0.2.7:41641"},
            "nodekey:cccc": {"ID": "n3", "HostName": "peer-a", "DNSName": "peer-a.tailnet-example.ts.net.", "OS": "android",
                "TailscaleIPs": ["100.64.0.10"], "Online": true},
            "nodekey:dddd": {"ID": "n4", "HostName": "no-address", "DNSName": "no-address.tailnet-example.ts.net.", "OS": "linux",
                "TailscaleIPs": [], "Online": true}
        }
    }"#;

    fn status(json: &str) -> Option<TailscaleStatus> {
        TailscaleStatus::parse(json.as_bytes())
    }

    #[test]
    fn lists_online_peers_first_then_by_name_and_skips_peers_without_address() {
        let views = peer_views(status(STATUS).as_ref());
        let names: Vec<_> = views.iter().map(|p| (p.name.as_str(), p.online)).collect();
        assert_eq!(names, [("peer-a", true), ("peer-b", true), ("zeta-laptop", false)]);
    }

    #[test]
    fn prefers_the_ipv4_address_and_keeps_the_magicdns_name_for_display() {
        let views = peer_views(status(STATUS).as_ref());
        let b = views.iter().find(|p| p.name == "peer-b").unwrap();
        assert_eq!(b.address, "100.64.0.20");
        assert_eq!(b.dns_name, "peer-b.tailnet-example.ts.net");
    }

    #[test]
    fn every_address_it_offers_passes_the_manual_address_validation() {
        for peer in peer_views(status(STATUS).as_ref()) {
            assert!(parse_manual_address(&peer.address).is_ok(), "{}", peer.address);
        }
    }

    #[test]
    fn falls_back_to_ipv6_when_a_peer_has_no_ipv4() {
        let json = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{"k":{"ID":"n","HostName":"peer-v6","DNSName":"","OS":"linux","TailscaleIPs":["fd7a:115c:a1e0::5"],"Online":true}}}"#;
        let views = peer_views(status(json).as_ref());
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].address, "fd7a:115c:a1e0::5");
        assert!(views[0].dns_name.is_empty());
    }

    #[test]
    fn nothing_without_a_running_tailscale() {
        assert!(peer_views(None).is_empty());
        let stopped = STATUS.replace("\"Running\"", "\"Stopped\"");
        assert!(peer_views(status(&stopped).as_ref()).is_empty());
    }

    #[test]
    fn garbage_is_not_a_status() {
        assert!(status("not json").is_none());
        assert!(peer_views(status("{}").as_ref()).is_empty());
    }

    #[test]
    fn typed_tailnet_names_resolve_through_the_peer_list() {
        let peers = peer_views(status(STATUS).as_ref());
        let resolve = |text: &str| resolve_tailnet_name(text, &peers);
        let preferred = bridge_proto::selection::ReceiverService::PREFERRED_PORT;
        assert_eq!(resolve("peer-a"), Some(Ok(SocketAddr::new("100.64.0.10".parse().unwrap(), preferred))));
        assert_eq!(resolve("PEER-B.tailnet-example.ts.net."), Some(Ok(SocketAddr::new("100.64.0.20".parse().unwrap(), preferred))));
        assert_eq!(resolve("peer-a:50000"), Some(Ok("100.64.0.10:50000".parse().unwrap())));
        assert!(matches!(resolve("peer-a:http"), Some(Err(_))), "a bad port is refused");
        assert_eq!(resolve("unknown-host"), None);
        assert_eq!(resolve(""), None);
        let v6 = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{"k":{"ID":"n","HostName":"peer-v6","DNSName":"","OS":"linux","TailscaleIPs":["fd7a:115c:a1e0::5"],"Online":true}}}"#;
        let peers = peer_views(status(v6).as_ref());
        assert_eq!(resolve_tailnet_name("peer-v6:50000", &peers), Some(Ok("[fd7a:115c:a1e0::5]:50000".parse().unwrap())));
    }

    #[test]
    fn names_and_addresses_are_told_apart() {
        assert!(looks_like_name("peer-a"));
        assert!(looks_like_name("peer-a.tailnet-example.ts.net:50000"));
        assert!(!looks_like_name("100.64.0.10"));
        assert!(!looks_like_name("fd7a:115c:a1e0::5"));
        assert!(!looks_like_name("not a host"));
    }
}
