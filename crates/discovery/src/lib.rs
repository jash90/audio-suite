//! DNS-SD boundary of the suite: advertise a service, browse for others.
//!
//! The receiver advertises `_macaudiobridge._udp` and browses
//! `_macaudiosrc._tcp` (see `docs/protocol.md`, section 6). Backends live
//! behind features (`mdns`), so the trait compiles on every target.

#[cfg(all(feature = "mdns", target_vendor = "apple"))]
mod dnssd_backend;
#[cfg(feature = "mdns")]
mod mdns_backend;
#[cfg(feature = "mdns")]
pub use mdns_backend::{host_label, qualified_type, MdnsDiscovery};

use std::net::IpAddr;
use std::sync::mpsc::Receiver;

/// Receiver audio service (UDP).
pub const RECEIVER_SERVICE_TYPE: &str = "_macaudiobridge._udp";
/// Mac sender control service (TCP).
pub const SOURCE_SERVICE_TYPE: &str = "_macaudiosrc._tcp";

/// A service to announce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advertisement {
    /// For example `_macaudiobridge._udp`.
    pub service_type: String,
    /// The visible instance name.
    pub instance_name: String,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

/// A resolved service instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInstance {
    pub service_type: String,
    pub instance_name: String,
    pub host_name: String,
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseEvent {
    /// Found or updated (addresses or TXT changed).
    Resolved(ServiceInstance),
    /// The instance went away.
    Removed { service_type: String, instance_name: String },
}

#[derive(Debug)]
pub enum DiscoveryError {
    Backend(String),
    InvalidName(String),
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoveryError::Backend(s) => write!(f, "discovery backend: {s}"),
            DiscoveryError::InvalidName(s) => write!(f, "invalid service name: {s}"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// Keeps an advertisement alive; dropping it withdraws the service.
pub trait AdvertisementHandle: Send {
    /// The name actually registered (a backend may rename on conflict).
    fn instance_name(&self) -> &str;
}

pub trait Discovery: Send {
    fn advertise(&self, ad: Advertisement) -> Result<Box<dyn AdvertisementHandle>, DiscoveryError>;
    /// Starts browsing; events arrive until the receiver is dropped.
    fn browse(&self, service_type: &str) -> Result<Receiver<BrowseEvent>, DiscoveryError>;
}
