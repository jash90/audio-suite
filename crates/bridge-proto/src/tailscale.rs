//! The parts of `tailscale status --json` the Mac uses (Swift
//! `TailscaleStatus.swift`): its own tailnet addresses and the peers (iOS
//! peers become receiver candidates "via Tailscale"). Pure parsing; running
//! the CLI is the app's job and is not ported.
//!
//! Path to a peer: `CurAddr` is the direct UDP endpoint (NAT traversal
//! succeeded); an empty `CurAddr` on an active peer means traffic goes
//! through the DERP relay named in `Relay`. An inactive peer has no current
//! path.

use std::collections::HashMap;

use serde::Deserialize;

use crate::quality::TailscalePath;
use crate::trust::NetworkAddress;

/// One peer of the tailnet (Swift `TailscaleStatus.Peer`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscalePeer {
    pub id: String,
    /// First label of the MagicDNS name ("test-phone-1"), else the host name.
    pub name: String,
    /// Full MagicDNS name without the trailing dot.
    pub dns_name: String,
    pub os: String,
    pub addresses: Vec<String>,
    pub online: bool,
    pub active: bool,
    /// Direct endpoint ("192.168.10.131:41641"), "" when none.
    pub current_address: String,
    /// Home / current DERP region ("dr1").
    pub relay: String,
}

impl TailscalePeer {
    pub fn is_ios(&self) -> bool {
        self.os.to_lowercase() == "ios"
    }

    pub fn path(&self) -> TailscalePath {
        if !self.current_address.is_empty() {
            return TailscalePath::Direct;
        }
        if self.active {
            TailscalePath::Relay
        } else {
            TailscalePath::Unknown
        }
    }

    /// The address to stream to: IPv4 first.
    pub fn preferred_address(&self) -> Option<&str> {
        self.addresses.first().map(String::as_str)
    }
}

/// Parsed `tailscale status --json` (Swift `TailscaleStatus`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscaleStatus {
    /// "Running" when connected; "Stopped", "NeedsLogin", … otherwise.
    pub backend_state: String,
    pub self_addresses: Vec<String>,
    pub self_name: String,
    pub peers: Vec<TailscalePeer>,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    self_peer: Option<RawPeer>,
    #[serde(rename = "Peer")]
    peer: Option<HashMap<String, RawPeer>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPeer {
    #[serde(rename = "ID")]
    id: Option<String>,
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
    online: Option<bool>,
    active: Option<bool>,
    cur_addr: Option<String>,
    relay: Option<String>,
}

impl TailscaleStatus {
    pub fn new(backend_state: String, self_addresses: Vec<String>, self_name: String, peers: Vec<TailscalePeer>) -> Self {
        TailscaleStatus { backend_state, self_addresses, self_name, peers }
    }

    pub fn is_running(&self) -> bool {
        self.backend_state == "Running"
    }

    pub fn ios_peers(&self) -> Vec<&TailscalePeer> {
        self.peers.iter().filter(|peer| peer.is_ios()).collect()
    }

    /// The peer owning `address` (one of its tailnet IPs).
    pub fn peer_owning(&self, address: &str) -> Option<&TailscalePeer> {
        self.peers.iter().find(|peer| peer.addresses.iter().any(|a| a == address))
    }

    /// Parses the CLI's JSON; None when it is not a status document.
    pub fn parse(data: &[u8]) -> Option<TailscaleStatus> {
        let raw: Raw = serde_json::from_slice(data).ok()?;
        let state = raw.backend_state?;
        let mut peers: Vec<TailscalePeer> =
            raw.peer.unwrap_or_default().into_iter().map(|(key, value)| make_peer(key, value)).collect();
        peers.sort_by(|lhs, rhs| (lhs.name.to_lowercase(), &lhs.id).cmp(&(rhs.name.to_lowercase(), &rhs.id)));
        Some(TailscaleStatus {
            backend_state: state,
            self_addresses: NetworkAddress::ordered(raw.self_peer.as_ref().and_then(|s| s.tailscale_ips.as_deref()).unwrap_or(&[])),
            self_name: raw.self_peer.as_ref().map(short_name).unwrap_or_default(),
            peers,
        })
    }
}

fn make_peer(key: String, raw: RawPeer) -> TailscalePeer {
    TailscalePeer {
        name: short_name(&raw),
        id: raw.id.unwrap_or(key),
        dns_name: raw.dns_name.as_deref().unwrap_or("").trim_matches('.').to_owned(),
        os: raw.os.unwrap_or_default(),
        addresses: NetworkAddress::ordered(raw.tailscale_ips.as_deref().unwrap_or(&[])),
        online: raw.online.unwrap_or(false),
        active: raw.active.unwrap_or(false),
        current_address: raw.cur_addr.unwrap_or_default(),
        relay: raw.relay.unwrap_or_default(),
    }
}

/// "test-phone-1" from "test-phone-1.tailabc123.ts.net." (iOS reports the useless
/// host name "localhost"). Like Swift `split`, empty labels are skipped.
fn short_name(raw: &RawPeer) -> String {
    if let Some(label) = raw.dns_name.as_deref().and_then(|dns| dns.split('.').find(|label| !label.is_empty())) {
        return label.to_owned();
    }
    raw.host_name.clone().unwrap_or_else(|| "?".to_owned())
}
