//! Advertising through the system Bonjour daemon (mDNSResponder, `dns_sd.h`
//! in libSystem) on Apple platforms.
//!
//! mdns-sd answers the local daemon only over loopback, so on a Mac the
//! service is invisible to Network.framework browsers on the same machine
//! (the Mac sender's `NWBrowser` ignores it). Registering with the daemon
//! publishes the service with the host's own name and addresses on every
//! interface, exactly like an iPhone receiver does.

use std::ffi::{c_char, c_void, CString};

use crate::{Advertisement, AdvertisementHandle, DiscoveryError};

type DnsServiceRef = *mut c_void;

extern "C" {
    fn DNSServiceRegister(
        sd_ref: *mut DnsServiceRef,
        flags: u32,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_network_order: u16,
        txt_len: u16,
        txt_record: *const c_void,
        callback: *const c_void,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRefDeallocate(sd_ref: DnsServiceRef);
}

/// A live registration; dropping it withdraws the service.
pub struct DnssdAdvertisement {
    sd_ref: DnsServiceRef,
    instance_name: String,
}

// The ref is only used again in `drop`, from whichever thread owns the handle.
unsafe impl Send for DnssdAdvertisement {}

impl AdvertisementHandle for DnssdAdvertisement {
    fn instance_name(&self) -> &str {
        &self.instance_name
    }
}

impl Drop for DnssdAdvertisement {
    fn drop(&mut self) {
        // SAFETY: `sd_ref` came from a successful DNSServiceRegister and is
        // deallocated exactly once.
        unsafe { DNSServiceRefDeallocate(self.sd_ref) };
    }
}

/// TXT record in DNS wire form: length-prefixed `key=value` strings.
pub(crate) fn txt_record(pairs: &[(String, String)]) -> Result<Vec<u8>, DiscoveryError> {
    let mut out = Vec::new();
    for (key, value) in pairs {
        let entry = format!("{key}={value}");
        let len = u8::try_from(entry.len()).map_err(|_| DiscoveryError::InvalidName(format!("TXT entry too long: {key}")))?;
        out.push(len);
        out.extend_from_slice(entry.as_bytes());
    }
    if out.is_empty() {
        out.push(0);
    }
    Ok(out)
}

pub fn advertise(ad: &Advertisement) -> Result<DnssdAdvertisement, DiscoveryError> {
    let invalid = |e: std::ffi::NulError| DiscoveryError::InvalidName(e.to_string());
    let name = CString::new(ad.instance_name.as_str()).map_err(invalid)?;
    let regtype = CString::new(ad.service_type.trim_end_matches('.').trim_end_matches(".local")).map_err(invalid)?;
    let txt = txt_record(&ad.txt)?;
    let txt_len = u16::try_from(txt.len()).map_err(|_| DiscoveryError::InvalidName("TXT record too long".into()))?;
    let mut sd_ref: DnsServiceRef = std::ptr::null_mut();
    // SAFETY: all pointers are valid for the call; a null callback is allowed
    // (the daemon then needs no result processing on our side).
    let error = unsafe {
        DNSServiceRegister(
            &mut sd_ref,
            0,
            0,
            name.as_ptr(),
            regtype.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            ad.port.to_be(),
            txt_len,
            txt.as_ptr().cast(),
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if error != 0 || sd_ref.is_null() {
        return Err(DiscoveryError::Backend(format!("DNSServiceRegister failed: {error}")));
    }
    Ok(DnssdAdvertisement { sd_ref, instance_name: ad.instance_name.clone() })
}

#[cfg(test)]
mod tests {
    use super::txt_record;

    #[test]
    fn txt_record_is_length_prefixed() {
        assert_eq!(txt_record(&[("v".into(), "4".into())]).unwrap(), b"\x03v=4");
        assert_eq!(txt_record(&[]).unwrap(), b"\x00");
    }
}
