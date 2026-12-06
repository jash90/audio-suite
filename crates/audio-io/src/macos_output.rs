//! macOS output devices from Core Audio: the default output (read and
//! set), the output device list, an output device's volume scalar and mute
//! (output scope, main element: what the volume keys and the menu-bar
//! slider change), and listeners for all of them. Port of the Swift Mac
//! sender's `BridgeDevice` (`Capture/BridgeDevice.swift`) and its
//! `DeviceEventObserver` registrations.
//!
//! Raw `AudioObject*` calls as in `bt-idle`'s `macos_input`: property
//! listeners run on a HAL thread and only push an [`OutputEvent`] into a
//! channel; the owner re-reads the properties. The HAL run loop is set to
//! "own thread" first, so a process without a running main run loop is
//! still called back. Device ids are not stable across coreaudiod restarts:
//! resolve by UID ([`device_by_uid`]) and re-watch ([`OutputWatcher::watch_device`])
//! when the id changes.

use std::ffi::{c_char, c_void};
use std::sync::mpsc::Sender;

use crate::macos_core_audio::{
    fourcc, AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectRemovePropertyListener,
    AudioObjectSetPropertyData, CFRelease, PropertyAddress, ELEMENT_MAIN, SCOPE_GLOBAL, SEL_DEVICES, SEL_RUN_LOOP,
    SYSTEM_OBJECT, UTF8,
};

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringGetLength(string: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(string: *const c_void, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
}

const SCOPE_OUTPUT: u32 = fourcc(b"outp");
const SCOPE_INPUT: u32 = fourcc(b"inpt");
/// `kAudioDevicePropertyDeviceCanBeDefaultDevice`.
const SEL_CAN_BE_DEFAULT: u32 = fourcc(b"dflt");
const SEL_DEFAULT_OUTPUT: u32 = fourcc(b"dOut");
const SEL_DEFAULT_INPUT: u32 = fourcc(b"dIn ");
const SEL_TRANSPORT: u32 = fourcc(b"tran");
const SEL_UID: u32 = fourcc(b"uid ");
const SEL_NAME: u32 = fourcc(b"lnam");
const SEL_STREAMS: u32 = fourcc(b"stm#");
const SEL_VOLUME_SCALAR: u32 = fourcc(b"volm");
const SEL_MUTE: u32 = fourcc(b"mute");
/// `kAudioDeviceTransportTypeBuiltIn`.
const TRANSPORT_BUILT_IN: u32 = fourcc(b"bltn");

fn addr(selector: u32, scope: u32) -> PropertyAddress {
    PropertyAddress { selector, scope, element: ELEMENT_MAIN }
}

/// An output device: Core Audio id (not stable across coreaudiod
/// restarts), UID (stable), name, built-in speakers / headphone jack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreAudioDevice {
    pub id: u32,
    pub uid: String,
    pub name: String,
    pub built_in: bool,
}

fn get_u32(object: u32, address: PropertyAddress) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: `value` is 4 writable bytes and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut value as *mut u32).cast())
    };
    (status == 0).then_some(value)
}

fn set_u32(object: u32, address: PropertyAddress, value: u32) -> bool {
    // SAFETY: 4 readable bytes.
    let status =
        unsafe { AudioObjectSetPropertyData(object, &address, 0, std::ptr::null(), 4, (&value as *const u32).cast()) };
    status == 0
}

fn get_f32(object: u32, address: PropertyAddress) -> Option<f32> {
    let mut value = 0f32;
    let mut size = 4u32;
    // SAFETY: `value` is 4 writable bytes (Float32) and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut value as *mut f32).cast())
    };
    (status == 0 && value.is_finite()).then_some(value)
}

fn get_string(object: u32, address: PropertyAddress) -> Option<String> {
    let mut raw: *const c_void = std::ptr::null();
    let mut size = std::mem::size_of::<*const c_void>() as u32;
    // SAFETY: Core Audio writes one retained CFStringRef, released below
    // (Get rule: the caller owns it).
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut raw as *mut *const c_void).cast())
    };
    if status != 0 || raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a valid CFString until the CFRelease.
    let text = unsafe {
        let capacity = CFStringGetMaximumSizeForEncoding(CFStringGetLength(raw), UTF8) + 1;
        let mut buffer = vec![0u8; capacity.max(1) as usize];
        let ok = CFStringGetCString(raw, buffer.as_mut_ptr().cast(), buffer.len() as isize, UTF8) != 0;
        CFRelease(raw);
        ok.then(|| {
            let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
            String::from_utf8_lossy(&buffer[..end]).into_owned()
        })
    };
    text
}

fn has_output_streams(object: u32) -> bool {
    let mut size = 0u32;
    let address = addr(SEL_STREAMS, SCOPE_OUTPUT);
    // SAFETY: `size` is a valid out-pointer.
    let status = unsafe { AudioObjectGetPropertyDataSize(object, &address, 0, std::ptr::null(), &mut size) };
    status == 0 && size > 0
}

fn all_device_ids() -> Vec<u32> {
    let address = addr(SEL_DEVICES, SCOPE_GLOBAL);
    let mut size = 0u32;
    // SAFETY: valid out-pointer.
    if unsafe { AudioObjectGetPropertyDataSize(SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size) } != 0 || size == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u32; size as usize / 4];
    // SAFETY: `ids` holds `size` bytes.
    let status =
        unsafe { AudioObjectGetPropertyData(SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size, ids.as_mut_ptr().cast()) };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate(size as usize / 4);
    ids
}

/// UID, name and built-in-ness of a device (Swift `outputDeviceInfo`).
pub fn device_info(id: u32) -> Option<CoreAudioDevice> {
    let uid = get_string(id, addr(SEL_UID, SCOPE_GLOBAL))?;
    let name = get_string(id, addr(SEL_NAME, SCOPE_GLOBAL)).unwrap_or_else(|| uid.clone());
    let built_in = get_u32(id, addr(SEL_TRANSPORT, SCOPE_GLOBAL)) == Some(TRANSPORT_BUILT_IN);
    Some(CoreAudioDevice { id, uid, name, built_in })
}

/// Every device with at least one output stream (Swift `outputDevices`).
pub fn output_devices() -> Vec<CoreAudioDevice> {
    all_device_ids().into_iter().filter(|id| has_output_streams(*id)).filter_map(device_info).collect()
}

/// The devices macOS offers in its Sound settings for input (`input`) or
/// for output, in the system's order: those that can be the default device
/// in that direction. A raw device list also holds helper devices (an
/// app's "UI Sounds" twin, a meeting app's private device) that Sound
/// settings leave out.
pub fn sound_settings_devices(input: bool) -> Vec<CoreAudioDevice> {
    let scope = if input { SCOPE_INPUT } else { SCOPE_OUTPUT };
    all_device_ids()
        .into_iter()
        .filter(|id| get_u32(*id, addr(SEL_CAN_BE_DEFAULT, scope)) == Some(1))
        .filter_map(device_info)
        .collect()
}

/// The names of [`sound_settings_devices`].
pub fn sound_settings_device_names(input: bool) -> Vec<String> {
    sound_settings_devices(input).into_iter().map(|d| d.name).collect()
}

/// The device with this UID (Swift `BridgeDevice.deviceID`, by walking the
/// device list instead of a CFString qualifier).
pub fn device_by_uid(uid: &str) -> Option<u32> {
    all_device_ids().into_iter().find(|id| get_string(*id, addr(SEL_UID, SCOPE_GLOBAL)).as_deref() == Some(uid))
}

/// The system default output device id.
pub fn default_output_device() -> Option<u32> {
    default_device(false)
}

/// Makes `id` the system default output (Swift `setDefaultOutputDevice`).
pub fn set_default_output_device(id: u32) -> bool {
    set_default_device(false, id)
}

/// The system default input (`input`) or output device id: what Sound
/// settings show as selected.
pub fn default_device(input: bool) -> Option<u32> {
    let selector = if input { SEL_DEFAULT_INPUT } else { SEL_DEFAULT_OUTPUT };
    get_u32(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL)).filter(|id| *id != 0)
}

/// Makes `id` the system default input (`input`) or output, as picking it
/// in Sound settings does.
pub fn set_default_device(input: bool, id: u32) -> bool {
    let selector = if input { SEL_DEFAULT_INPUT } else { SEL_DEFAULT_OUTPUT };
    set_u32(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL), id)
}

/// The output volume scalar (0 to 1) of a device's main element.
pub fn volume_scalar(id: u32) -> Option<f32> {
    get_f32(id, addr(SEL_VOLUME_SCALAR, SCOPE_OUTPUT))
}

pub fn set_volume_scalar(id: u32, volume: f32) -> bool {
    set_volume_on(id, ELEMENT_MAIN, volume)
}

fn set_volume_on(id: u32, element: u32, volume: f32) -> bool {
    let value = volume.clamp(0.0, 1.0);
    let address = PropertyAddress { selector: SEL_VOLUME_SCALAR, scope: SCOPE_OUTPUT, element };
    // SAFETY: 4 readable bytes (Float32).
    let status =
        unsafe { AudioObjectSetPropertyData(id, &address, 0, std::ptr::null(), 4, (&value as *const f32).cast()) };
    status == 0
}

/// The channel elements with a volume control of their own (left and
/// right): a device without a main volume is set through them.
const CHANNEL_ELEMENTS: [u32; 2] = [1, 2];

fn channel_volumes(id: u32) -> Vec<(u32, f32)> {
    CHANNEL_ELEMENTS
        .into_iter()
        .filter_map(|element| {
            get_f32(id, PropertyAddress { selector: SEL_VOLUME_SCALAR, scope: SCOPE_OUTPUT, element }).map(|v| (element, v))
        })
        .collect()
}

/// The output volume (0 to 1) the volume keys change: the main element's,
/// else the loudest channel's. `None`: the device has no volume control
/// (a display over HDMI).
pub fn output_volume(id: u32) -> Option<f32> {
    volume_scalar(id).or_else(|| channel_volumes(id).into_iter().map(|(_, v)| v).reduce(f32::max)).map(|v| v.clamp(0.0, 1.0))
}

/// Sets [`output_volume`]: the main element, else every channel.
pub fn set_output_volume(id: u32, volume: f32) -> bool {
    if volume_scalar(id).is_some() {
        return set_volume_scalar(id, volume);
    }
    let channels = channel_volumes(id);
    !channels.is_empty() && channels.into_iter().all(|(element, _)| set_volume_on(id, element, volume))
}

pub fn is_muted(id: u32) -> Option<bool> {
    get_u32(id, addr(SEL_MUTE, SCOPE_OUTPUT)).map(|v| v != 0)
}

pub fn set_muted(id: u32, muted: bool) -> bool {
    set_u32(id, addr(SEL_MUTE, SCOPE_OUTPUT), u32::from(muted))
}

/// Something a listener noticed; carries nothing beyond what to re-read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputEvent {
    DefaultOutputChanged,
    /// A device appeared or went away (the driver installed or removed, a
    /// headset plugged in).
    DevicesChanged,
    /// The watched device's volume or mute changed.
    VolumeChanged,
}

extern "C" fn on_property(_object: u32, count: u32, addresses: *const PropertyAddress, client: *mut c_void) -> i32 {
    // SAFETY: `client` is the `Sender` boxed in `OutputWatcher`, alive until
    // the listeners are removed in `Drop`. `Sender::send` never blocks.
    let tx = unsafe { &*(client as *const Sender<OutputEvent>) };
    for i in 0..count as usize {
        // SAFETY: Core Audio passes `count` valid addresses.
        let selector = unsafe { (*addresses.add(i)).selector };
        let event = match selector {
            SEL_DEFAULT_OUTPUT => OutputEvent::DefaultOutputChanged,
            SEL_DEVICES => OutputEvent::DevicesChanged,
            SEL_VOLUME_SCALAR | SEL_MUTE => OutputEvent::VolumeChanged,
            _ => continue,
        };
        let _ = tx.send(event);
    }
    0
}

const SYSTEM_SELECTORS: [u32; 2] = [SEL_DEFAULT_OUTPUT, SEL_DEVICES];
const DEVICE_SELECTORS: [u32; 2] = [SEL_VOLUME_SCALAR, SEL_MUTE];

/// The listeners: default output and device list on the system object,
/// volume and mute on one device (re-pointed with [`Self::watch_device`]).
pub struct OutputWatcher {
    /// Boxed so the pointer handed to Core Audio stays valid when the
    /// watcher moves.
    tx: Box<Sender<OutputEvent>>,
    device: Option<u32>,
}

impl OutputWatcher {
    pub fn new(tx: Sender<OutputEvent>) -> Result<Self, String> {
        let watcher = Self { tx: Box::new(tx), device: None };
        let null_loop: *const c_void = std::ptr::null();
        let run_loop = addr(SEL_RUN_LOOP, SCOPE_GLOBAL);
        // SAFETY: the property takes a CFRunLoopRef by value; NULL (the HAL's
        // own thread) is documented.
        unsafe {
            AudioObjectSetPropertyData(
                SYSTEM_OBJECT,
                &run_loop,
                0,
                std::ptr::null(),
                std::mem::size_of::<*const c_void>() as u32,
                (&null_loop as *const *const c_void).cast(),
            );
        }
        for selector in SYSTEM_SELECTORS {
            watcher
                .add(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL))
                .map_err(|s| format!("Core Audio listener failed (OSStatus {s})"))?;
        }
        Ok(watcher)
    }

    fn client(&self) -> *mut c_void {
        (&*self.tx as *const Sender<OutputEvent>).cast_mut().cast()
    }

    fn add(&self, object: u32, address: PropertyAddress) -> Result<(), i32> {
        // SAFETY: the client pointer outlives the listener (removed in
        // `Drop` / `watch_device`).
        let status = unsafe { AudioObjectAddPropertyListener(object, &address, on_property, self.client()) };
        if status == 0 {
            Ok(())
        } else {
            Err(status)
        }
    }

    fn remove(&self, object: u32, address: PropertyAddress) {
        // A bad-object status is normal for a device that just went away.
        // SAFETY: the same pointer that was registered.
        unsafe { AudioObjectRemovePropertyListener(object, &address, on_property, self.client()) };
    }

    /// Watches the volume and mute of `device` (`None`: of none). Nothing
    /// changes when it is the one already watched.
    pub fn watch_device(&mut self, device: Option<u32>) {
        if device == self.device {
            return;
        }
        if let Some(old) = self.device.take() {
            for selector in DEVICE_SELECTORS {
                self.remove(old, addr(selector, SCOPE_OUTPUT));
            }
        }
        if let Some(id) = device {
            for selector in DEVICE_SELECTORS {
                // A device without the control (no listener) is fine: the
                // 1 Hz pass still reads it.
                let _ = self.add(id, addr(selector, SCOPE_OUTPUT));
            }
        }
        self.device = device;
    }
}

impl Drop for OutputWatcher {
    fn drop(&mut self) {
        self.watch_device(None);
        for selector in SYSTEM_SELECTORS {
            self.remove(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fourcc_constants_match_the_headers() {
        assert_eq!(SEL_DEFAULT_OUTPUT, 0x644F_7574);
        assert_eq!(SEL_DEFAULT_INPUT, 0x6449_6E20);
        assert_eq!(SEL_CAN_BE_DEFAULT, 0x6466_6C74);
        assert_eq!(SCOPE_INPUT, 0x696E_7074);
        assert_eq!(SEL_VOLUME_SCALAR, 0x766F_6C6D);
        assert_eq!(SEL_MUTE, 0x6D75_7465);
        assert_eq!(SCOPE_OUTPUT, 0x6F75_7470);
        assert_eq!(TRANSPORT_BUILT_IN, 0x626C_746E);
        assert_eq!(SEL_UID, 0x7569_6420);
        assert_eq!(SEL_NAME, 0x6C6E_616D);
    }

    /// Read-only: lists the output devices, the default output and the
    /// bridge's volume (`cargo test -p audio-io -- --ignored`). Changes
    /// nothing.
    #[test]
    #[ignore = "reads this Mac's Core Audio devices"]
    fn reads_the_output_devices() {
        let devices = output_devices();
        for device in &devices {
            println!("{device:?}");
        }
        assert!(!devices.is_empty());
        let default = default_output_device().and_then(device_info);
        println!("default: {default:?}");
        assert!(default.is_some());
        if let Some(bridge) = device_by_uid("dev.jash90.MacAudioBridge.Device") {
            println!("bridge {bridge}: volume {:?}, muted {:?}", volume_scalar(bridge), is_muted(bridge));
        }
    }

    /// Switches the default input to another device Sound settings offer
    /// and back (`cargo test -p audio-io -- --ignored`): the input only, so
    /// nothing that plays is interrupted. Needs two input devices.
    #[test]
    #[ignore = "changes this Mac's default input for a moment"]
    fn sets_the_default_input_and_restores_it() {
        let inputs = sound_settings_devices(true);
        let before = default_device(true).expect("a default input");
        assert!(inputs.iter().any(|d| d.id == before), "the default input is one Sound settings offer");
        let Some(other) = inputs.iter().find(|d| d.id != before) else { return };
        assert!(set_default_device(true, other.id));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while default_device(true) != Some(other.id) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let switched = default_device(true);
        assert!(set_default_device(true, before));
        assert_eq!(switched, Some(other.id));
    }
}
