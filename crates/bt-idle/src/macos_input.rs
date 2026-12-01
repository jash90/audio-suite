//! macOS platform input: "is a Bluetooth output device running somewhere" from CoreAudio.
//!
//! Swift's `AudioMonitor` watches `kAudioDevicePropertyDeviceIsRunningSomewhere` on the default
//! output device. Here the property is watched on every Bluetooth output device (transport type
//! Bluetooth or BluetoothLE), so playback to the speakers while headphones idle does not keep
//! them connected, and a headphone that is not the default output is still covered. Each device
//! is mapped to the IOBluetooth address the backend needs (CoreAudio UID `AA-BB-CC-DD-EE-FF:output`,
//! with a unique-name fallback for BLE devices whose UID is not an address).
//!
//! CoreAudio property listeners run on a HAL thread and only push an [`Event`] into a channel;
//! the host thread reads the properties and drives `PlaybackDetector` and `IdleController`.
//! The HAL run loop is set to "own thread" first, otherwise a command-line process (no running
//! main run loop) would never be called back.

use std::ffi::c_void;
use std::sync::mpsc::Sender;

use objc2::rc::Retained;
use objc2_foundation::NSString;

use crate::backend::BtDeviceInfo;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> i32;
    fn AudioObjectAddPropertyListener(object: u32, address: *const PropertyAddress, listener: Listener, client: *mut c_void) -> i32;
    fn AudioObjectRemovePropertyListener(object: u32, address: *const PropertyAddress, listener: Listener, client: *mut c_void) -> i32;
}

type Listener = extern "C" fn(u32, u32, *const PropertyAddress, *mut c_void) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const SYSTEM_OBJECT: u32 = 1;
const SCOPE_GLOBAL: u32 = fourcc(b"glob");
const SCOPE_OUTPUT: u32 = fourcc(b"outp");
const ELEMENT_MAIN: u32 = 0;
const SEL_DEVICES: u32 = fourcc(b"dev#");
const SEL_DEFAULT_OUTPUT: u32 = fourcc(b"dOut");
const SEL_RUN_LOOP: u32 = fourcc(b"rnlp");
const SEL_RUNNING_SOMEWHERE: u32 = fourcc(b"gone");
const SEL_TRANSPORT: u32 = fourcc(b"tran");
const SEL_UID: u32 = fourcc(b"uid ");
const SEL_NAME: u32 = fourcc(b"lnam");
const SEL_STREAMS: u32 = fourcc(b"stm#");
/// `kAudioDeviceTransportTypeBluetooth` / `kAudioDeviceTransportTypeBluetoothLE`.
const TRANSPORT_BLUETOOTH: u32 = fourcc(b"blue");
const TRANSPORT_BLUETOOTH_LE: u32 = fourcc(b"blea");

fn addr(selector: u32, scope: u32) -> PropertyAddress {
    PropertyAddress { selector, scope, element: ELEMENT_MAIN }
}

/// Properties of one CoreAudio device, as far as classification needs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceProps {
    pub id: u32,
    pub name: String,
    pub uid: String,
    pub transport: u32,
    pub has_output: bool,
}

pub fn is_bluetooth_transport(transport: u32) -> bool {
    transport == TRANSPORT_BLUETOOTH || transport == TRANSPORT_BLUETOOTH_LE
}

/// A Bluetooth device that has output streams (a headset's microphone-only entry is not one).
pub fn is_bluetooth_output(props: &DeviceProps) -> bool {
    props.has_output && is_bluetooth_transport(props.transport)
}

/// `aa-bb-cc-dd-ee-ff` from `AA-BB-CC-DD-EE-FF`, `AA:BB:CC:DD:EE:FF` or a CoreAudio UID such as
/// `AA-BB-CC-DD-EE-FF:output`; `None` when the text does not start with six hex octets.
pub fn parse_bt_address(text: &str) -> Option<String> {
    let tokens: Vec<&str> = text.trim().split(['-', ':']).collect();
    let is_octet = |t: &str| t.len() == 2 && t.bytes().all(|b| b.is_ascii_hexdigit());
    if tokens.len() < 6 || !tokens[..6].iter().all(|t| is_octet(t)) {
        return None;
    }
    // Anything after the sixth octet must be a suffix like "output", not more octets.
    if tokens.len() > 6 && is_octet(tokens[6]) {
        return None;
    }
    Some(tokens[..6].join("-").to_lowercase())
}

/// The backend's address string for a CoreAudio device: by address in the UID, else by a name
/// that is unique among the connected devices.
pub fn resolve_address(props: &DeviceProps, connected: &[BtDeviceInfo]) -> Option<String> {
    if let Some(parsed) = parse_bt_address(&props.uid) {
        if let Some(d) = connected.iter().find(|d| parse_bt_address(&d.address).as_deref() == Some(parsed.as_str())) {
            return Some(d.address.clone());
        }
    }
    let name = props.name.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut same = connected.iter().filter(|d| d.name.trim().to_lowercase() == name);
    match (same.next(), same.next()) {
        (Some(d), None) => Some(d.address.clone()),
        _ => None,
    }
}

/// One Bluetooth output device being watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtOutput {
    pub id: u32,
    pub name: String,
    pub uid: String,
    /// IOBluetooth address, when the device could be mapped.
    pub address: Option<String>,
}

/// Combines per-device "running" reads into the one flag `PlaybackDetector` takes: any busy
/// device wins; no readable device gives `None` unless there is simply nothing to watch.
pub fn any_running(reads: &[Option<bool>]) -> Option<bool> {
    if reads.is_empty() {
        return Some(false);
    }
    if reads.contains(&Some(true)) {
        return Some(true);
    }
    reads.contains(&Some(false)).then_some(false)
}

/// Something the HAL thread noticed. Carries no data beyond what to re-read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// `DeviceIsRunningSomewhere` changed on this device.
    Running(u32),
    /// A device appeared or went away.
    DevicesChanged,
    /// The default output device changed.
    DefaultOutputChanged,
}

extern "C" fn on_property(object: u32, count: u32, addresses: *const PropertyAddress, client: *mut c_void) -> i32 {
    // SAFETY: `client` is the `Sender` boxed in `BtOutputMonitor`, alive until the listeners are
    // removed in `Drop`. `Sender` is `Sync`; `send` never blocks and does not panic.
    let tx = unsafe { &*(client as *const Sender<Event>) };
    for i in 0..count as usize {
        // SAFETY: CoreAudio passes `count` valid addresses.
        let selector = unsafe { (*addresses.add(i)).selector };
        let event = match selector {
            SEL_RUNNING_SOMEWHERE => Event::Running(object),
            SEL_DEVICES => Event::DevicesChanged,
            SEL_DEFAULT_OUTPUT => Event::DefaultOutputChanged,
            _ => continue,
        };
        let _ = tx.send(event);
    }
    0
}

fn get_u32(object: u32, address: PropertyAddress) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: `value` is 4 writable bytes and `size` says so.
    let status = unsafe { AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut value as *mut u32).cast()) };
    (status == 0).then_some(value)
}

fn get_string(object: u32, address: PropertyAddress) -> Option<String> {
    let mut raw: *mut NSString = std::ptr::null_mut();
    let mut size = std::mem::size_of::<*mut NSString>() as u32;
    // SAFETY: CoreAudio writes one retained CFStringRef (toll-free bridged NSString), which
    // `Retained::from_raw` takes ownership of (Get rule: the caller releases).
    let status = unsafe { AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut raw as *mut *mut NSString).cast()) };
    if status != 0 {
        return None;
    }
    let owned = unsafe { Retained::from_raw(raw) }?;
    Some(owned.to_string())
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
    let status = unsafe { AudioObjectGetPropertyData(SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size, ids.as_mut_ptr().cast()) };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate(size as usize / 4);
    ids
}

pub fn device_props(id: u32) -> Option<DeviceProps> {
    let transport = get_u32(id, addr(SEL_TRANSPORT, SCOPE_GLOBAL))?;
    Some(DeviceProps {
        id,
        name: get_string(id, addr(SEL_NAME, SCOPE_GLOBAL)).unwrap_or_default(),
        uid: get_string(id, addr(SEL_UID, SCOPE_GLOBAL)).unwrap_or_default(),
        transport,
        has_output: has_output_streams(id),
    })
}

/// The system default output device id, if any.
pub fn default_output_device() -> Option<u32> {
    get_u32(SYSTEM_OBJECT, addr(SEL_DEFAULT_OUTPUT, SCOPE_GLOBAL)).filter(|id| *id != 0)
}

/// `DeviceIsRunningSomewhere` of one device; `None` when the read fails (device gone).
pub fn is_running_somewhere(id: u32) -> Option<bool> {
    get_u32(id, addr(SEL_RUNNING_SOMEWHERE, SCOPE_GLOBAL)).map(|v| v != 0)
}

/// Every output device with its transport, for diagnostics (`suite bt-idle` prints it at start).
pub fn output_devices() -> Vec<DeviceProps> {
    all_device_ids().into_iter().filter_map(device_props).filter(|p| p.has_output).collect()
}

/// Registers the CoreAudio listeners and keeps them in step with the device list.
pub struct BtOutputMonitor {
    /// Boxed so the pointer handed to CoreAudio stays valid when the monitor moves.
    tx: Box<Sender<Event>>,
    listening: Vec<u32>,
}

impl BtOutputMonitor {
    /// Registers the system-level listeners (device list, default output). Call [`rescan`]
    /// next to attach the per-device ones.
    ///
    /// [`rescan`]: BtOutputMonitor::rescan
    pub fn new(tx: Sender<Event>) -> Result<Self, String> {
        let monitor = Self { tx: Box::new(tx), listening: Vec::new() };
        // Own HAL thread for notifications (NULL run loop), see the module doc.
        let null_loop: *const c_void = std::ptr::null();
        let run_loop = addr(SEL_RUN_LOOP, SCOPE_GLOBAL);
        // SAFETY: the property takes a CFRunLoopRef by value; NULL is documented.
        unsafe {
            AudioObjectSetPropertyData(SYSTEM_OBJECT, &run_loop, 0, std::ptr::null(), std::mem::size_of::<*const c_void>() as u32, (&null_loop as *const *const c_void).cast());
        }
        for selector in [SEL_DEVICES, SEL_DEFAULT_OUTPUT] {
            monitor.add(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL)).map_err(|s| format!("CoreAudio listener failed (OSStatus {s})"))?;
        }
        Ok(monitor)
    }

    fn client(&self) -> *mut c_void {
        (&*self.tx as *const Sender<Event>).cast_mut().cast()
    }

    fn add(&self, object: u32, address: PropertyAddress) -> Result<(), i32> {
        // SAFETY: the client pointer outlives the listener (removed in `Drop` / `rescan`).
        let status = unsafe { AudioObjectAddPropertyListener(object, &address, on_property, self.client()) };
        if status == 0 {
            Ok(())
        } else {
            Err(status)
        }
    }

    fn remove(&self, object: u32, address: PropertyAddress) {
        // A bad-object status is the normal outcome for a device that just went away.
        // SAFETY: same pointer that was registered.
        unsafe { AudioObjectRemovePropertyListener(object, &address, on_property, self.client()) };
    }

    /// Re-reads the device list, moves the "running" listeners to the current Bluetooth outputs
    /// and returns them with their backend addresses.
    pub fn rescan(&mut self, connected: &[BtDeviceInfo]) -> Vec<BtOutput> {
        for id in std::mem::take(&mut self.listening) {
            self.remove(id, addr(SEL_RUNNING_SOMEWHERE, SCOPE_GLOBAL));
        }
        let mut outputs = Vec::new();
        for id in all_device_ids() {
            let Some(props) = device_props(id) else { continue };
            if !is_bluetooth_output(&props) {
                continue;
            }
            if self.add(id, addr(SEL_RUNNING_SOMEWHERE, SCOPE_GLOBAL)).is_ok() {
                self.listening.push(id);
            }
            let address = resolve_address(&props, connected);
            outputs.push(BtOutput { id, name: props.name, uid: props.uid, address });
        }
        outputs
    }
}

impl Drop for BtOutputMonitor {
    fn drop(&mut self) {
        for id in std::mem::take(&mut self.listening) {
            self.remove(id, addr(SEL_RUNNING_SOMEWHERE, SCOPE_GLOBAL));
        }
        for selector in [SEL_DEVICES, SEL_DEFAULT_OUTPUT] {
            self.remove(SYSTEM_OBJECT, addr(selector, SCOPE_GLOBAL));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(name: &str, uid: &str, transport: u32, has_output: bool) -> DeviceProps {
        DeviceProps { id: 7, name: name.into(), uid: uid.into(), transport, has_output }
    }

    fn bt(address: &str, name: &str) -> BtDeviceInfo {
        BtDeviceInfo { address: address.into(), name: name.into(), is_connected: true }
    }

    #[test]
    fn fourcc_constants_match_the_headers() {
        assert_eq!(TRANSPORT_BLUETOOTH, 0x626C_7565);
        assert_eq!(TRANSPORT_BLUETOOTH_LE, 0x626C_6561);
        assert_eq!(SEL_RUNNING_SOMEWHERE, 0x676F_6E65);
        assert_eq!(SEL_DEFAULT_OUTPUT, 0x644F_7574);
    }

    #[test]
    fn classifies_bluetooth_outputs_only() {
        assert!(is_bluetooth_output(&props("WH", "x", TRANSPORT_BLUETOOTH, true)));
        assert!(is_bluetooth_output(&props("Buds", "x", TRANSPORT_BLUETOOTH_LE, true)));
        assert!(!is_bluetooth_output(&props("WH mic", "x", TRANSPORT_BLUETOOTH, false)));
        assert!(!is_bluetooth_output(&props("Speakers", "x", fourcc(b"bltn"), true)));
        assert!(!is_bluetooth_output(&props("USB", "x", fourcc(b"usb "), true)));
    }

    #[test]
    fn parses_addresses_and_uids() {
        assert_eq!(parse_bt_address("AA-BB-CC-DD-EE-FF:output").as_deref(), Some("aa-bb-cc-dd-ee-ff"));
        assert_eq!(parse_bt_address("aa-bb-cc-dd-ee-ff").as_deref(), Some("aa-bb-cc-dd-ee-ff"));
        assert_eq!(parse_bt_address("AA:BB:CC:DD:EE:FF").as_deref(), Some("aa-bb-cc-dd-ee-ff"));
        assert_eq!(parse_bt_address("AA:BB:CC:DD:EE:FF:output").as_deref(), Some("aa-bb-cc-dd-ee-ff"));
    }

    #[test]
    fn rejects_non_addresses() {
        assert_eq!(parse_bt_address("BuiltInSpeakerDevice"), None);
        assert_eq!(parse_bt_address("AA-BB-CC-DD-EE"), None);
        assert_eq!(parse_bt_address("AA-BB-CC-DD-EE-GG"), None);
        assert_eq!(parse_bt_address("AA-BB-CC-DD-EE-FF-00"), None);
        assert_eq!(parse_bt_address("3F2504E0-4F89-11D3-9A0C-0305E82C3301"), None);
        assert_eq!(parse_bt_address(""), None);
    }

    #[test]
    fn maps_by_address_to_the_backend_string() {
        let connected = [bt("11-22-33-44-55-66", "Other"), bt("AA-BB-CC-DD-EE-FF", "Sony")];
        let p = props("Sony", "AA-BB-CC-DD-EE-FF:output", TRANSPORT_BLUETOOTH, true);
        assert_eq!(resolve_address(&p, &connected).as_deref(), Some("AA-BB-CC-DD-EE-FF"));
    }

    #[test]
    fn falls_back_to_a_unique_name() {
        let connected = [bt("11-22-33-44-55-66", "Buds"), bt("aa-bb-cc-dd-ee-ff", "Sony")];
        let ble = props(" buds ", "6B2F0000-0000-0000-0000-000000000000", TRANSPORT_BLUETOOTH_LE, true);
        assert_eq!(resolve_address(&ble, &connected).as_deref(), Some("11-22-33-44-55-66"));
        let twins = [bt("11-22-33-44-55-66", "Buds"), bt("22-22-33-44-55-66", "Buds")];
        assert_eq!(resolve_address(&ble, &twins), None);
        assert_eq!(resolve_address(&props("", "x", TRANSPORT_BLUETOOTH, true), &connected), None);
    }

    #[test]
    fn combines_running_reads() {
        assert_eq!(any_running(&[]), Some(false));
        assert_eq!(any_running(&[Some(false), Some(true), None]), Some(true));
        assert_eq!(any_running(&[Some(false), None]), Some(false));
        assert_eq!(any_running(&[None]), None);
    }
}
