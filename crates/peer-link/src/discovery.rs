//! DNS-SD names and TXT keys for `_audiosuite-peer._tcp`
//! (`docs/m8-spec.md`, section 3). Advertising and browsing go through the
//! `discovery` crate; TXT data is a hint, never proof of identity.

use discovery::{Advertisement, ServiceInstance};

use crate::message::PROTOCOL_VERSION;
use crate::PeerId;

/// The peer service. `audiosuite-peer` is 15 characters, the RFC 6335
/// maximum for a service name.
pub const PEER_SERVICE_TYPE: &str = "_audiosuite-peer._tcp";

/// What a browser learns about a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAnnouncement {
    pub instance_name: String,
    pub id: PeerId,
    pub version: u8,
    /// A pairing window is open.
    pub pairing: bool,
    pub addresses: Vec<std::net::IpAddr>,
    pub port: u16,
}

pub fn advertisement(instance_name: &str, id: PeerId, port: u16, pairing: bool) -> Advertisement {
    let mut txt = vec![("v".to_owned(), PROTOCOL_VERSION.to_string()), ("id".to_owned(), id.to_hex())];
    if pairing {
        txt.push(("pair".to_owned(), "1".to_owned()));
    }
    Advertisement { service_type: PEER_SERVICE_TYPE.to_owned(), instance_name: instance_name.to_owned(), port, txt }
}

/// Reads a resolved instance; `None` when the TXT record lacks a valid id
/// or version.
pub fn parse_announcement(instance: &ServiceInstance) -> Option<PeerAnnouncement> {
    let get = |key: &str| instance.txt.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let id = PeerId::from_hex(get("id")?).ok()?;
    let version = get("v")?.parse::<u8>().ok()?;
    Some(PeerAnnouncement {
        instance_name: instance.instance_name.clone(),
        id,
        version,
        pairing: get("pair") == Some("1"),
        addresses: instance.addresses.clone(),
        port: instance.port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_name_fits_rfc_6335() {
        let name = PEER_SERVICE_TYPE.trim_start_matches('_').trim_end_matches("._tcp");
        assert_eq!(name.len(), 15);
    }

    #[test]
    fn announcement_round_trip() {
        let id = PeerId([0x5a; 16]);
        let ad = advertisement("Studio", id, 50123, true);
        let instance = ServiceInstance {
            service_type: ad.service_type.clone(),
            instance_name: ad.instance_name.clone(),
            host_name: "studio.local.".into(),
            addresses: vec!["192.168.1.5".parse().unwrap()],
            port: ad.port,
            txt: ad.txt.clone(),
        };
        let parsed = parse_announcement(&instance).unwrap();
        assert_eq!((parsed.id, parsed.version, parsed.pairing, parsed.port), (id, PROTOCOL_VERSION, true, 50123));
        let mut no_id = instance.clone();
        no_id.txt.retain(|(k, _)| k != "id");
        assert!(parse_announcement(&no_id).is_none());
        let closed = advertisement("Studio", id, 1, false);
        assert!(!closed.txt.iter().any(|(k, _)| k == "pair"));
    }
}
