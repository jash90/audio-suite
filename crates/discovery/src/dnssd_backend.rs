//! Advertising through the system Bonjour daemon (mDNSResponder, `dns_sd.h`
//! in libSystem) on Apple platforms.
//!
//! mdns-sd answers the local daemon only over loopback, so on a Mac the
//! service is invisible to Network.framework browsers on the same machine
//! (the Mac sender's `NWBrowser` ignores it). Registering with the daemon
//! publishes the service with the host's own name and addresses on every
//! interface, exactly like an iPhone receiver does.
//!
//! The daemon renames a service whose name is taken ("Name (2)"), so the
//! registration waits up to [`REPLY_TIMEOUT`] for the daemon's reply and
//! reports the name actually registered.

use std::ffi::{c_char, c_int, c_short, c_void, CStr, CString};
use std::time::Duration;

/// How long `advertise` waits for the registration reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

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
    fn DNSServiceRefSockFD(sd_ref: DnsServiceRef) -> c_int;
    fn DNSServiceProcessResult(sd_ref: DnsServiceRef) -> i32;
    fn poll(fds: *mut PollFd, count: u32, timeout_ms: c_int) -> c_int;
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

const POLLIN: c_short = 0x0001;

/// What the registration reply said: the registered name or an error.
#[derive(Default)]
struct Reply {
    name: Option<String>,
    error: i32,
}

/// `DNSServiceRegisterReply`.
extern "C" fn register_reply(
    _sd_ref: DnsServiceRef,
    _flags: u32,
    error: i32,
    name: *const c_char,
    _regtype: *const c_char,
    _domain: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: `context` is the `Reply` that `advertise` keeps alive while it
    // processes the result; `name` is a C string owned by the daemon library
    // for the duration of the callback.
    let reply = unsafe { &mut *context.cast::<Reply>() };
    reply.error = error;
    if error == 0 && !name.is_null() {
        reply.name = Some(unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned());
    }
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
    let mut reply = Box::new(Reply::default());
    let context: *mut Reply = &mut *reply;
    // SAFETY: all pointers are valid for the call. The callback runs only
    // inside DNSServiceProcessResult below, while `reply` is alive.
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
            register_reply as *const c_void,
            context.cast(),
        )
    };
    if error != 0 || sd_ref.is_null() {
        return Err(DiscoveryError::Backend(format!("DNSServiceRegister failed: {error}")));
    }
    let mut advertisement = DnssdAdvertisement { sd_ref, instance_name: ad.instance_name.clone() };
    // SAFETY: `sd_ref` is a live registration; `poll` gets one valid pollfd.
    let ready = unsafe {
        let mut fd = PollFd { fd: DNSServiceRefSockFD(sd_ref), events: POLLIN, revents: 0 };
        fd.fd >= 0 && poll(&mut fd, 1, REPLY_TIMEOUT.as_millis() as c_int) > 0
    };
    if !ready {
        // No reply yet: keep the requested name.
        return Ok(advertisement);
    }
    // SAFETY: the socket is readable, so this does not block; it calls
    // `register_reply` with `context`, which `reply` still owns.
    let processed = unsafe { DNSServiceProcessResult(sd_ref) };
    if processed != 0 || reply.error != 0 {
        return Err(DiscoveryError::Backend(format!("registration failed: {}", reply.error.min(processed))));
    }
    // Update in place: `advertisement` owns `sd_ref`, and dropping it
    // deregisters the service.
    if let Some(name) = reply.name.take() {
        advertisement.instance_name = name;
    }
    Ok(advertisement)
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
