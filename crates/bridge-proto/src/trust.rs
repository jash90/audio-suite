//! Address classification and the control-channel trust rule
//! (Swift `NetworkAddress.swift`).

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
