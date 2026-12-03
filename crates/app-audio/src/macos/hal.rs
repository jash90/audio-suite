//! Property access on Core Audio objects (`AudioObjectGetPropertyData` and friends).

use objc2_core_audio::{
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector, AudioObjectSetPropertyData,
};
use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::c_void;
use std::ptr::{null, NonNull};

pub(crate) const GLOBAL: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal;
pub(crate) const INPUT: AudioObjectPropertyScope = kAudioObjectPropertyScopeInput;
pub(crate) const OUTPUT: AudioObjectPropertyScope = kAudioObjectPropertyScopeOutput;

pub(crate) fn address(selector: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// An `OSStatus` as text: its four-character code when printable (`'!obj'`), else the number.
pub(crate) fn status_text(status: i32) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("'{}'", String::from_utf8_lossy(&bytes))
    } else {
        status.to_string()
    }
}

pub(crate) fn check(status: i32, what: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{what} failed ({})", status_text(status)))
    }
}

/// Reads a fixed-size plain value.
///
/// # Safety
/// `T` must be the property's exact C type (a plain number or id).
unsafe fn get_plain<T: Copy + Default>(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Result<T, i32> {
    let mut value = T::default();
    let mut size = std::mem::size_of::<T>() as u32;
    let status = AudioObjectGetPropertyData(
        object,
        NonNull::from(&address),
        0,
        null(),
        NonNull::from(&mut size),
        NonNull::from(&mut value).cast(),
    );
    if status != 0 {
        Err(status)
    } else {
        Ok(value)
    }
}

/// A `UInt32` / `pid_t` / `AudioObjectID` property.
pub(crate) fn get_u32(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Result<u32, i32> {
    // SAFETY: the callers only pass properties whose type is a 32-bit integer.
    unsafe { get_plain::<u32>(object, address) }
}

/// A `Float64` property.
pub(crate) fn get_f64(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Result<f64, i32> {
    // SAFETY: the callers only pass `Float64` properties.
    unsafe { get_plain::<f64>(object, address) }
}

/// Size in bytes of a property's value.
pub(crate) fn get_size(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Result<u32, i32> {
    let mut size = 0u32;
    // SAFETY: valid pointers to locals; no qualifier.
    let status =
        unsafe { AudioObjectGetPropertyDataSize(object, NonNull::from(&address), 0, null(), NonNull::from(&mut size)) };
    if status != 0 {
        Err(status)
    } else {
        Ok(size)
    }
}

/// An array of `AudioObjectID`s.
pub(crate) fn get_ids(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Result<Vec<AudioObjectID>, i32> {
    let size = get_size(object, address)?;
    let mut ids = vec![0 as AudioObjectID; size as usize / std::mem::size_of::<AudioObjectID>()];
    if ids.is_empty() {
        return Ok(ids);
    }
    let mut size = (ids.len() * std::mem::size_of::<AudioObjectID>()) as u32;
    // SAFETY: the vector holds `size` bytes of `AudioObjectID`s, the property's element type.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(ids.as_mut_ptr()).cast(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    ids.truncate(size as usize / std::mem::size_of::<AudioObjectID>());
    Ok(ids)
}

/// A `CFString` property (the caller owns the returned reference, which is released here).
pub(crate) fn get_string(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Option<String> {
    let mut value: *const CFString = null();
    let mut size = std::mem::size_of::<*const CFString>() as u32;
    // SAFETY: the property is a `CFStringRef`, written into a pointer-sized local.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: Core Audio returns a +1 reference ("the caller is responsible for releasing").
    let string = unsafe { CFRetained::from_raw(value) };
    let text = string.to_string();
    (!text.is_empty()).then_some(text)
}

/// Writes a property from raw bytes.
///
/// # Safety
/// `data` must point to `size` bytes laid out as the property's C type.
pub(crate) unsafe fn set_raw(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    size: u32,
    data: *const c_void,
) -> i32 {
    match NonNull::new(data.cast_mut()) {
        Some(data) => AudioObjectSetPropertyData(object, NonNull::from(&address), 0, null(), size, data),
        None => -50, // paramErr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_read_as_four_character_codes() {
        assert_eq!(status_text(i32::from_be_bytes(*b"!obj")), "'!obj'");
        assert_eq!(status_text(-50), "-50");
        assert!(check(0, "x").is_ok());
        assert_eq!(check(-50, "Creating the tap").unwrap_err(), "Creating the tap failed (-50)");
    }
}
