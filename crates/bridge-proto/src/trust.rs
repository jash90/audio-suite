//! Address classification and the control-channel trust rule
//! (Swift `NetworkAddress.swift`).

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

/// What kind of network an IP address belongs to, as far as the bridge
/// cares: the local network (Bonjour reaches it), the Tailscale tailnet
/// (the Internet path), or anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NetworkAddressKind {
    Loopback,
    /// Private (RFC 1918), link-local and unique-local addresses: the LAN.
    Lan,
    /// Tailscale: 100.64.0.0/10 and fd7a:115c:a1e0::/48.
    Tailnet,
    /// Public or otherwise unknown.
    Other,
}

/// Swift `CharacterSet.whitespaces`: tab plus the Unicode space separators
/// (Zs), not line breaks.
pub(crate) fn is_swift_whitespace(c: char) -> bool {
    c == '\t'
        || matches!(
            c,
            ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
        )
}

/// Swift `trimmingCharacters(in: .whitespaces)`.
pub(crate) fn trim_whitespaces(text: &str) -> &str {
    text.trim_matches(is_swift_whitespace)
}

/// Private (RFC 1918), link-local and loopback addresses (Swift
/// `LocalNetworkAddress`, `ControlProtocol.swift`).
pub struct LocalNetworkAddress;

impl LocalNetworkAddress {
    /// Private (RFC 1918), link-local and loopback IPv4; false unless
    /// `bytes` has exactly 4 bytes.
    pub fn is_local_ipv4(bytes: &[u8]) -> bool {
        if bytes.len() != 4 {
            return false;
        }
        match (bytes[0], bytes[1]) {
            (10, _) | (127, _) | (192, 168) | (169, 254) => true,
            (172, second) => (16..=31).contains(&second),
            _ => false,
        }
    }

    /// Loopback, link-local (fe80::/10), unique-local (fc00::/7) and
    /// IPv4-mapped local IPv6; false unless `bytes` has exactly 16 bytes.
    pub fn is_local_ipv6(bytes: &[u8]) -> bool {
        if bytes.len() != 16 {
            return false;
        }
        if bytes[..15].iter().all(|&b| b == 0) && bytes[15] == 1 {
            return true;
        }
        if bytes[0] == 0xFE && bytes[1] & 0xC0 == 0x80 {
            return true;
        }
        if bytes[0] & 0xFE == 0xFC {
            return true;
        }
        if bytes[..10].iter().all(|&b| b == 0) && bytes[10] == 0xFF && bytes[11] == 0xFF {
            return Self::is_local_ipv4(&bytes[12..16]);
        }
        false
    }
}

/// Address classification and the control-channel trust rule (Swift
/// `NetworkAddress`).
///
/// Trust: control commands are accepted from loopback, LAN and tailnet
/// addresses; everything else is refused. Tailscale authenticates every
/// peer of a tailnet, so a tailnet address is as trusted as a LAN one; there
/// is no authentication of our own.
pub struct NetworkAddress;

impl NetworkAddress {
    /// The Tailscale IPv6 ULA prefix fd7a:115c:a1e0::/48.
    pub const TAILNET_IPV6_PREFIX: [u8; 6] = [0xFD, 0x7A, 0x11, 0x5C, 0xA1, 0xE0];

    /// None unless `bytes` has exactly 4 bytes.
    pub fn kind_ipv4(bytes: &[u8]) -> Option<NetworkAddressKind> {
        if bytes.len() != 4 {
            return None;
        }
        if bytes[0] == 127 {
            return Some(NetworkAddressKind::Loopback);
        }
        // 100.64.0.0/10: second octet 64...127.
        if bytes[0] == 100 && bytes[1] & 0xC0 == 0x40 {
            return Some(NetworkAddressKind::Tailnet);
        }
        Some(if LocalNetworkAddress::is_local_ipv4(bytes) { NetworkAddressKind::Lan } else { NetworkAddressKind::Other })
    }

    /// None unless `bytes` has exactly 16 bytes.
    pub fn kind_ipv6(bytes: &[u8]) -> Option<NetworkAddressKind> {
        if bytes.len() != 16 {
            return None;
        }
        if bytes[..15].iter().all(|&b| b == 0) && bytes[15] == 1 {
            return Some(NetworkAddressKind::Loopback);
        }
        if bytes[..6] == Self::TAILNET_IPV6_PREFIX {
            return Some(NetworkAddressKind::Tailnet);
        }
        if bytes[..10].iter().all(|&b| b == 0) && bytes[10] == 0xFF && bytes[11] == 0xFF {
            return Self::kind_ipv4(&bytes[12..16]);
        }
        Some(if LocalNetworkAddress::is_local_ipv6(bytes) { NetworkAddressKind::Lan } else { NetworkAddressKind::Other })
    }

    /// Classifies a parsed address.
    pub fn kind_of(address: IpAddr) -> NetworkAddressKind {
        let kind = match address {
            IpAddr::V4(v4) => Self::kind_ipv4(&v4.octets()),
            IpAddr::V6(v6) => Self::kind_ipv6(&v6.octets()),
        };
        kind.unwrap_or(NetworkAddressKind::Other)
    }

    /// Classifies a textual IP literal ("100.64.1.2", "fd7a:…",
    /// "[fe80::1%en0]"); None for a host name (MagicDNS "test-phone-1") or
    /// garbage.
    pub fn kind(text: &str) -> Option<NetworkAddressKind> {
        if let Some(bytes) = Self::ipv4_bytes(text) {
            return Self::kind_ipv4(&bytes);
        }
        if let Some(bytes) = Self::ipv6_bytes(text) {
            return Self::kind_ipv6(&bytes);
        }
        None
    }

    /// Whether a peer of this kind may send control commands.
    pub fn is_trusted_for_control(kind: Option<NetworkAddressKind>) -> bool {
        match kind {
            Some(NetworkAddressKind::Loopback | NetworkAddressKind::Lan | NetworkAddressKind::Tailnet) => true,
            Some(NetworkAddressKind::Other) | None => false,
        }
    }

    pub fn is_tailnet(text: &str) -> bool {
        Self::kind(text) == Some(NetworkAddressKind::Tailnet)
    }

    /// Whether `text` is an IP literal (not a host name).
    pub fn is_ip_literal(text: &str) -> bool {
        Self::kind(text).is_some()
    }

    /// Dotted-quad IPv4 (surrounding spaces and tabs ignored).
    pub fn ipv4_bytes(text: &str) -> Option<[u8; 4]> {
        trim_whitespaces(text).parse::<Ipv4Addr>().ok().map(|a| a.octets())
    }

    /// IPv6 literal, optionally in brackets and with a zone ("%en0"), which
    /// is dropped (surrounding spaces and tabs ignored).
    pub fn ipv6_bytes(text: &str) -> Option<[u8; 16]> {
        let mut literal = trim_whitespaces(text);
        if literal.len() >= 2 && literal.starts_with('[') && literal.ends_with(']') {
            literal = &literal[1..literal.len() - 1];
        }
        if let Some(percent) = literal.find('%') {
            literal = &literal[..percent];
        }
        literal.parse::<Ipv6Addr>().ok().map(|a| a.octets())
    }

    /// IPv4 before IPv6, otherwise sorted; duplicates removed (Swift
    /// `InterfaceAddresses.ordered`; `InterfaceAddresses.current()` reads
    /// getifaddrs and is not ported).
    pub fn ordered<S: AsRef<str>>(addresses: &[S]) -> Vec<String> {
        let unique: BTreeSet<&str> = addresses.iter().map(AsRef::as_ref).collect();
        let mut list: Vec<String> = unique.into_iter().map(str::to_owned).collect();
        list.sort_by(|lhs, rhs| {
            let lhs_v4 = Self::ipv4_bytes(lhs).is_some();
            let rhs_v4 = Self::ipv4_bytes(rhs).is_some();
            rhs_v4.cmp(&lhs_v4).then_with(|| lhs.cmp(rhs))
        });
        list
    }
}
