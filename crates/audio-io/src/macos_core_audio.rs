//! Core Audio declarations shared by [`crate::macos_output`] and
//! [`crate::macos_mic`]. One set of `extern` declarations per symbol: two
//! modules each declaring `AudioObjectAddPropertyListener` with their own
//! `PropertyAddress` type is a clashing declaration.

use std::ffi::c_void;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    pub(crate) fn AudioObjectGetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    pub(crate) fn AudioObjectSetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> i32;
    pub(crate) fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const PropertyAddress,
        listener: Listener,
        client: *mut c_void,
    ) -> i32;
    pub(crate) fn AudioObjectRemovePropertyListener(
        object: u32,
        address: *const PropertyAddress,
        listener: Listener,
        client: *mut c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub(crate) fn CFRelease(object: *const c_void);
}

/// `AudioObjectPropertyListenerProc`.
pub(crate) type Listener = extern "C" fn(u32, u32, *const PropertyAddress, *mut c_void) -> i32;

/// `AudioObjectPropertyAddress`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PropertyAddress {
    pub(crate) selector: u32,
    pub(crate) scope: u32,
    pub(crate) element: u32,
}

pub(crate) const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// `kAudioObjectSystemObject`.
pub(crate) const SYSTEM_OBJECT: u32 = 1;
pub(crate) const SCOPE_GLOBAL: u32 = fourcc(b"glob");
/// `kAudioObjectPropertyElementMain`.
pub(crate) const ELEMENT_MAIN: u32 = 0;
pub(crate) const SEL_DEVICES: u32 = fourcc(b"dev#");
pub(crate) const SEL_RUN_LOOP: u32 = fourcc(b"rnlp");
/// `kCFStringEncodingUTF8`.
pub(crate) const UTF8: u32 = 0x0800_0100;
