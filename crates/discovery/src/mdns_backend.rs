//! mdns-sd backend (feature `mdns`).
//!
//! Runs its own responder on UDP 5353 next to the system one (mDNSResponder
//! on macOS, Avahi on Linux, Windows' own mDNS); mdns-sd binds the port with
//! address reuse, so they coexist.

use std::sync::mpsc;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::{Advertisement, AdvertisementHandle, BrowseEvent, Discovery, DiscoveryError, ServiceInstance};

const DOMAIN: &str = "local.";
/// RFC 6763: an instance name is one DNS label, at most 63 bytes.
const MAX_INSTANCE_NAME_BYTES: usize = 63;

fn backend(e: mdns_sd::Error) -> DiscoveryError {
    DiscoveryError::Backend(e.to_string())
}

/// `_x._udp` -> `_x._udp.local.`; an already qualified type is kept.
pub fn qualified_type(service_type: &str) -> String {
    let t = service_type.trim_end_matches('.');
    if t.ends_with(".local") {
        format!("{t}.")
    } else {
        format!("{t}.{DOMAIN}")
    }
}

/// Host label derived from the instance name: lowercase ASCII letters,
/// digits and single hyphens, at most 40 bytes, `audio-suite` when nothing is
/// left. Used as `<label>.local.` for the A/AAAA records of the service.
pub fn host_label(instance_name: &str) -> String {
    let mut label = String::new();
    for ch in instance_name.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            label.push(c);
        } else if !label.is_empty() && !label.ends_with('-') {
            label.push('-');
        }
        if label.len() >= 40 {
            break;
        }
    }
    let label = label.trim_matches('-').to_string();
    if label.is_empty() {
        "audio-suite".to_string()
    } else {
        label
    }
}

fn validate_instance_name(name: &str) -> Result<(), DiscoveryError> {
    if name.trim().is_empty() {
        return Err(DiscoveryError::InvalidName("empty instance name".into()));
    }
    if name.len() > MAX_INSTANCE_NAME_BYTES {
        return Err(DiscoveryError::InvalidName(format!(
            "instance name is {} bytes, the limit is {MAX_INSTANCE_NAME_BYTES}",
            name.len()
        )));
    }
    Ok(())
}

/// [`Discovery`] over mdns-sd: all interfaces, IPv4 and IPv6.
pub struct MdnsDiscovery {
    daemon: ServiceDaemon,
}

impl MdnsDiscovery {
    pub fn new() -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new().map_err(backend)?;
        Ok(Self { daemon })
    }

    /// One-line-per-item report of the bound sockets and the interfaces the
    /// daemon joined (for logs and `suite` diagnostics).
    pub fn status_report(&self) -> Result<String, DiscoveryError> {
        let status = self.daemon.status().map_err(backend)?;
        let status = status
            .recv_timeout(Duration::from_secs(1))
            .map_err(|e| DiscoveryError::Backend(e.to_string()))?;
        let running = match status {
            mdns_sd::DaemonStatus::Running(r) => r,
            _ => return Ok("daemon shut down".to_string()),
        };
        let mut out = format!(
            "ipv4 socket bound={} ipv6 socket bound={}\n",
            running.ipv4_socket().is_bound(),
            running.ipv6_socket().is_bound()
        );
        for intf in running.enabled_intfs() {
            let describe = |m: Option<&mdns_sd::Membership>| match m {
                None => "-".to_string(),
                Some(m) => format!("joined={} {:?}", m.is_joined(), m.addrs()),
            };
            out.push_str(&format!(
                "{} (#{}) v4: {} v6: {}\n",
                intf.name(),
                intf.index(),
                describe(intf.ipv4()),
                describe(intf.ipv6())
            ));
        }
        Ok(out)
    }
}

impl Drop for MdnsDiscovery {
    fn drop(&mut self) {
        if let Ok(status) = self.daemon.shutdown() {
            let _ = status.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// Limitation: mdns-sd may rename the host on a conflict (reported as
/// `DaemonEvent::NameChange`), but this handle always reports the requested
/// instance name. Receiver names carry a random 4-character suffix, so an
/// instance-name conflict is not expected.
struct MdnsAdvertisement {
    daemon: ServiceDaemon,
    fullname: String,
    instance_name: String,
}

impl AdvertisementHandle for MdnsAdvertisement {
    fn instance_name(&self) -> &str {
        &self.instance_name
    }
}

impl Drop for MdnsAdvertisement {
    fn drop(&mut self) {
        // Graceful: sends goodbye packets (TTL 0) so browsers drop us at once.
        if let Ok(status) = self.daemon.unregister(&self.fullname) {
            let _ = status.recv_timeout(Duration::from_secs(1));
        }
    }
}

fn txt_pairs(props: &mdns_sd::TxtProperties) -> Vec<(String, String)> {
    props.iter().map(|p| (p.key().to_string(), p.val_str().to_string())).collect()
}

impl MdnsDiscovery {
    /// Advertises with mdns-sd itself (every platform but Apple's).
    #[cfg_attr(target_vendor = "apple", allow(dead_code))]
    fn advertise_mdns(&self, ad: Advertisement) -> Result<Box<dyn AdvertisementHandle>, DiscoveryError> {
        let ty = qualified_type(&ad.service_type);
        let host = format!("{}.{DOMAIN}", host_label(&ad.instance_name));
        let props: Vec<(&str, &str)> = ad.txt.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        // No fixed addresses: `enable_addr_auto` publishes the addresses of
        // every enabled interface (IPv4 and IPv6) and follows changes.
        let info = ServiceInfo::new(&ty, &ad.instance_name, &host, "", ad.port, &props[..])
            .map_err(|e| DiscoveryError::InvalidName(e.to_string()))?
            .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        self.daemon.register(info).map_err(backend)?;
        Ok(Box::new(MdnsAdvertisement { daemon: self.daemon.clone(), fullname, instance_name: ad.instance_name }))
    }
}

impl Discovery for MdnsDiscovery {
    fn advertise(&self, ad: Advertisement) -> Result<Box<dyn AdvertisementHandle>, DiscoveryError> {
        validate_instance_name(&ad.instance_name)?;
        // On Apple platforms the system daemon must own the record, or
        // browsers on this machine (the Mac sender) never see it: mdns-sd
        // answers the local daemon over loopback only.
        #[cfg(target_vendor = "apple")]
        return Ok(Box::new(crate::dnssd_backend::advertise(&ad)?));
        #[cfg(not(target_vendor = "apple"))]
        self.advertise_mdns(ad)
    }

    /// Events arrive on a forwarding thread. When the returned receiver is
    /// dropped, browsing stops at the next event from the network or when
    /// this `MdnsDiscovery` is dropped.
    fn browse(&self, service_type: &str) -> Result<mpsc::Receiver<BrowseEvent>, DiscoveryError> {
        let ty = qualified_type(service_type);
        let events = self.daemon.browse(&ty).map_err(backend)?;
        let daemon = self.daemon.clone();
        let (tx, rx) = mpsc::channel();
        let short_type = ty.trim_end_matches(DOMAIN).trim_end_matches('.').to_string();
        std::thread::Builder::new()
            .name(format!("mdns-browse {short_type}"))
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    let mapped = match event {
                        ServiceEvent::ServiceResolved(s) => {
                            let mut addresses: Vec<_> = s.addresses.iter().map(|a| a.to_ip_addr()).collect();
                            addresses.sort();
                            BrowseEvent::Resolved(ServiceInstance {
                                service_type: short_type.clone(),
                                instance_name: mdns_sd::instance_name_unescaped(&s.fullname),
                                host_name: s.host.clone(),
                                addresses,
                                port: s.port,
                                txt: txt_pairs(&s.txt_properties),
                            })
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => BrowseEvent::Removed {
                            service_type: short_type.clone(),
                            instance_name: mdns_sd::instance_name_unescaped(&fullname),
                        },
                        ServiceEvent::SearchStopped(_) => break,
                        _ => continue,
                    };
                    if tx.send(mapped).is_err() {
                        break;
                    }
                }
                let _ = daemon.stop_browse(&ty);
            })
            .map_err(|e| DiscoveryError::Backend(e.to_string()))?;
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualifies_service_types() {
        assert_eq!(qualified_type("_macaudiobridge._udp"), "_macaudiobridge._udp.local.");
        assert_eq!(qualified_type("_macaudiobridge._udp.local."), "_macaudiobridge._udp.local.");
        assert_eq!(qualified_type("_macaudiosrc._tcp.local"), "_macaudiosrc._tcp.local.");
    }

    #[test]
    fn host_label_is_a_safe_dns_label() {
        assert_eq!(host_label("Bartek's PC 7KQ2"), "bartek-s-pc-7kq2");
        assert_eq!(host_label("Łódź  — PC"), "d-pc");
        assert_eq!(host_label("***"), "audio-suite");
        assert!(host_label(&"a".repeat(100)).len() <= 40);
    }

    #[test]
    fn rejects_empty_and_long_instance_names() {
        assert!(validate_instance_name(" ").is_err());
        assert!(validate_instance_name(&"x".repeat(64)).is_err());
        assert!(validate_instance_name(&"x".repeat(63)).is_ok());
        // 63 bytes, not 63 characters.
        assert!(validate_instance_name(&"ł".repeat(32)).is_err());
    }
}
