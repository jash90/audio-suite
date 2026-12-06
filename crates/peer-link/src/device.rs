//! Bluetooth devices: address, kind, and the [`DeviceControl`] trait the
//! handoff drives (`docs/m8-spec.md`, section 2).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

use hkdf::Hkdf;
use sha2::Sha256;

use crate::Error;
use crate::message::MAX_LISTED_DEVICES;
use crate::store::PairingKey;

/// A 48-bit Bluetooth device address, most significant byte first (the
/// order of the `aa:bb:cc:dd:ee:ff` text form).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceAddress(pub [u8; 6]);

impl fmt::Display for DeviceAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.0;
        write!(f, "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2], b[3], b[4], b[5])
    }
}

impl fmt::Debug for DeviceAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceAddress({self})")
    }
}

impl FromStr for DeviceAddress {
    type Err = Error;

    /// Accepts `aa:bb:cc:dd:ee:ff` or `aa-bb-cc-dd-ee-ff`, any case.
    fn from_str(s: &str) -> Result<Self, Error> {
        let parts: Vec<&str> = s.split([':', '-']).collect();
        if parts.len() != 6 {
            return Err(Error::Malformed("device address needs six hex pairs"));
        }
        let mut out = [0u8; 6];
        for (slot, part) in out.iter_mut().zip(parts) {
            if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::Malformed("device address needs six hex pairs"));
            }
            *slot = u8::from_str_radix(part, 16).map_err(|_| Error::Malformed("device address is not hex"))?;
        }
        Ok(DeviceAddress(out))
    }
}

/// What kind of device moves; decides only messages and fallbacks, the
/// Bluetooth calls are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// Headphones, speakers (major class Audio/Video).
    Audio,
    /// Keyboards, mice, trackpads (major class Peripheral).
    Hid,
    Other,
}

impl DeviceKind {
    /// Bluetooth Class of Device major class: 0x04 Audio/Video, 0x05
    /// Peripheral.
    pub fn from_major_class(major: u32) -> Self {
        match major {
            0x04 => DeviceKind::Audio,
            0x05 => DeviceKind::Hid,
            _ => DeviceKind::Other,
        }
    }
    pub(crate) fn code(self) -> u8 {
        match self {
            DeviceKind::Audio => 1,
            DeviceKind::Hid => 2,
            DeviceKind::Other => 3,
        }
    }
    pub(crate) fn from_code(code: u8) -> Result<Self, Error> {
        match code {
            1 => Ok(DeviceKind::Audio),
            2 => Ok(DeviceKind::Hid),
            3 => Ok(DeviceKind::Other),
            _ => Err(Error::Malformed("unknown device kind")),
        }
    }
}

impl fmt::Display for DeviceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DeviceKind::Audio => "audio",
            DeviceKind::Hid => "hid",
            DeviceKind::Other => "other",
        })
    }
}

/// A device as the other side of a session may name it: an opaque id that
/// is stable for one pair of peers and reveals no address
/// (`docs/phone-handoff.md`, section 5.2). Safe to log and to show.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub [u8; 16]);

impl DeviceId {
    /// The id of `address` for a pair of peers: HKDF-SHA256 over the
    /// pairing key, so that another pair gets other ids and nobody without
    /// the key can tell ids apart from random ones.
    pub fn derive(key: &PairingKey, address: DeviceAddress) -> Self {
        let hk = Hkdf::<Sha256>::new(None, &key.0);
        let mut id = [0u8; 16];
        hk.expand(&[b"peer-link 2 device id".as_slice(), &address.0].concat(), &mut id).expect("16 bytes is a valid HKDF length");
        DeviceId(id)
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({self})")
    }
}

impl FromStr for DeviceId {
    type Err = Error;

    /// 32 hex digits.
    fn from_str(s: &str) -> Result<Self, Error> {
        if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Malformed("device id needs 32 hex digits"));
        }
        let mut out = [0u8; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| Error::Malformed("device id is not hex"))?;
        }
        Ok(DeviceId(out))
    }
}

/// One device of a list sent to a peer ([`DeviceEntry::list`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub id: DeviceId,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
}

impl DeviceEntry {
    /// The paired devices of `devices` for a peer: sorted by name (so two
    /// reads compare equal when nothing changed), at most
    /// [`MAX_LISTED_DEVICES`]. A device without a name, or one whose "name"
    /// is its address, is listed as "Bluetooth device": the address never
    /// leaves this computer.
    pub fn list(ids: &DeviceIds, devices: &[DeviceInfo]) -> Vec<DeviceEntry> {
        let mut list: Vec<DeviceEntry> = devices
            .iter()
            .filter(|d| d.paired)
            .map(|d| DeviceEntry { id: ids.id(d.address), name: shown_name(&d.name).to_owned(), kind: d.kind, connected: d.connected })
            .collect();
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        list.truncate(MAX_LISTED_DEVICES);
        list
    }
}

/// Whether a device's "name" is its Bluetooth address, in any of the
/// usual spellings: `aa:bb:cc:dd:ee:ff`, `aa-bb-cc-dd-ee-ff`,
/// `aa.bb.cc.dd.ee.ff` or bare hex, ignoring case and blanks. A device
/// without a name is known to the system under such a string.
pub fn is_address(name: &str) -> bool {
    let digits: Vec<char> = name.chars().filter(|c| !matches!(c, ':' | '-' | '.' | ' ' | '\t')).map(|c| c.to_ascii_lowercase()).collect();
    digits.len() == 12 && digits.iter().all(|c| c.is_ascii_hexdigit())
}

/// The name a peer or the user may see: never empty, never an address.
pub fn shown_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() || is_address(trimmed) {
        "Bluetooth device"
    } else {
        trimmed
    }
}

/// Device ids of one pair of peers, derived from their pairing key.
#[derive(Clone)]
pub struct DeviceIds {
    key: PairingKey,
}

impl DeviceIds {
    pub fn new(key: &PairingKey) -> Self {
        Self { key: key.clone() }
    }

    pub fn id(&self, address: DeviceAddress) -> DeviceId {
        DeviceId::derive(&self.key, address)
    }

    /// The paired device with `id`, if it is among `devices`.
    pub fn resolve(&self, devices: &[DeviceInfo], id: DeviceId) -> Option<DeviceInfo> {
        devices.iter().find(|d| d.paired && self.id(d.address) == id).cloned()
    }
}

impl fmt::Debug for DeviceIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceIds(..)")
    }
}

/// A paired device as the system reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub address: DeviceAddress,
    pub name: String,
    pub kind: DeviceKind,
    pub paired: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceError {
    /// The system does not know the address.
    Unknown,
    /// The device is not paired with this computer.
    NotPaired,
    /// Disconnect asked for a device that has no connection here.
    NotConnected,
    /// The OS call failed (`IOReturn` on macOS).
    Os(i32),
    /// Device control is not available on this platform or build.
    Unsupported,
    /// Bluetooth is turned off on this computer: nothing can connect.
    PoweredOff,
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceError::Unknown => f.write_str("unknown device"),
            DeviceError::NotPaired => f.write_str("device is not paired with this computer"),
            DeviceError::NotConnected => f.write_str("device is not connected here"),
            DeviceError::Os(code) => write!(f, "Bluetooth call failed (0x{:08x})", *code as u32),
            DeviceError::Unsupported => f.write_str("device control is not supported here"),
            DeviceError::PoweredOff => f.write_str("Bluetooth is off on this computer"),
        }
    }
}

impl std::error::Error for DeviceError {}

/// Release and take-over of one device by address.
///
/// `connect` on a device that is already connected must succeed;
/// `disconnect` on a device that is not connected must fail with
/// [`DeviceError::NotConnected`] (that is how "not the holder" is found).
pub trait DeviceControl: Send + Sync {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError>;
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError>;
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError>;
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError>;
    /// Bluetooth is on here, so a connect can work. Cheap: asked before a
    /// handoff that would connect a device here.
    fn powered(&self) -> bool {
        true
    }
}

/// Finds a paired device by address text or by a case-insensitive name
/// part. A name that matches several devices is an error.
pub fn find_device(devices: &[DeviceInfo], query: &str) -> Result<DeviceInfo, String> {
    if let Ok(address) = query.parse::<DeviceAddress>() {
        return devices
            .iter()
            .find(|d| d.address == address)
            .cloned()
            .ok_or_else(|| format!("no paired device with address {address}"));
    }
    let needle = query.to_lowercase();
    let exact: Vec<&DeviceInfo> = devices.iter().filter(|d| d.name.to_lowercase() == needle).collect();
    let matches: Vec<&DeviceInfo> = if exact.is_empty() {
        devices.iter().filter(|d| d.name.to_lowercase().contains(&needle)).collect()
    } else {
        exact
    };
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!("no paired device matches \"{query}\"")),
        many => Err(format!(
            "\"{query}\" matches {} devices: {}",
            many.len(),
            many.iter().map(|d| format!("{} ({})", d.name, d.address)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Forwards reads and logs writes without calling the inner control:
/// `--dry-run` and `listen --dry-run` never reach the radio.
pub struct DryRunDevices<D> {
    inner: D,
    log: Mutex<Vec<String>>,
}

impl<D: DeviceControl> DryRunDevices<D> {
    pub fn new(inner: D) -> Self {
        Self { inner, log: Mutex::new(Vec::new()) }
    }
    /// The writes that would have happened, in order.
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl<D: DeviceControl> DeviceControl for DryRunDevices<D> {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        self.inner.paired_devices()
    }
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        self.inner.device(address)
    }
    fn powered(&self) -> bool {
        self.inner.powered()
    }
    /// Answers as the real call would from the current state (Bluetooth
    /// off, not paired, unknown), without changing it.
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        if !self.inner.powered() {
            return Err(DeviceError::PoweredOff);
        }
        if !self.inner.device(address)?.paired {
            return Err(DeviceError::NotPaired);
        }
        self.log.lock().unwrap().push(format!("connect {address}"));
        Ok(())
    }
    /// Answers as the real call would from the current state (not
    /// connected, unknown), without changing it.
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        if !self.inner.device(address)?.connected {
            return Err(DeviceError::NotConnected);
        }
        self.log.lock().unwrap().push(format!("disconnect {address}"));
        Ok(())
    }
}

/// In-memory devices for tests and dry runs: a map of paired devices whose
/// connect/disconnect flip the `connected` flag, with optional scripted
/// failures.
#[derive(Default)]
pub struct FakeDevices {
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    devices: BTreeMap<DeviceAddress, DeviceInfo>,
    fail_connect: BTreeMap<DeviceAddress, DeviceError>,
    fail_disconnect: BTreeMap<DeviceAddress, DeviceError>,
    calls: Vec<String>,
    powered_off: bool,
}

impl FakeDevices {
    pub fn new(devices: impl IntoIterator<Item = DeviceInfo>) -> Self {
        let fake = Self::default();
        fake.state.lock().unwrap().devices = devices.into_iter().map(|d| (d.address, d)).collect();
        fake
    }
    pub fn fail_connect(&self, address: DeviceAddress, error: DeviceError) {
        self.state.lock().unwrap().fail_connect.insert(address, error);
    }
    pub fn fail_disconnect(&self, address: DeviceAddress, error: DeviceError) {
        self.state.lock().unwrap().fail_disconnect.insert(address, error);
    }
    /// Turns this computer's Bluetooth off (`false`) or on again.
    pub fn set_powered(&self, on: bool) {
        self.state.lock().unwrap().powered_off = !on;
    }
    pub fn is_connected(&self, address: DeviceAddress) -> bool {
        self.state.lock().unwrap().devices.get(&address).is_some_and(|d| d.connected)
    }
    pub fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }
}

impl DeviceControl for FakeDevices {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(self.state.lock().unwrap().devices.values().filter(|d| d.paired).cloned().collect())
    }
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        self.state.lock().unwrap().devices.get(&address).cloned().ok_or(DeviceError::Unknown)
    }
    fn powered(&self) -> bool {
        !self.state.lock().unwrap().powered_off
    }
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(format!("connect {address}"));
        if s.powered_off {
            return Err(DeviceError::PoweredOff);
        }
        if let Some(e) = s.fail_connect.get(&address).cloned() {
            return Err(e);
        }
        let d = s.devices.get_mut(&address).ok_or(DeviceError::Unknown)?;
        if !d.paired {
            return Err(DeviceError::NotPaired);
        }
        d.connected = true;
        Ok(())
    }
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(format!("disconnect {address}"));
        if let Some(e) = s.fail_disconnect.get(&address).cloned() {
            return Err(e);
        }
        let d = s.devices.get_mut(&address).ok_or(DeviceError::Unknown)?;
        if !d.connected {
            return Err(DeviceError::NotConnected);
        }
        d.connected = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(addr: &str, name: &str, connected: bool) -> DeviceInfo {
        DeviceInfo { address: addr.parse().unwrap(), name: name.into(), kind: DeviceKind::Hid, paired: true, connected }
    }

    #[test]
    fn addresses_parse_and_print() {
        let a: DeviceAddress = "04:52:C7:0a:0B:ff".parse().unwrap();
        assert_eq!(a.0, [0x04, 0x52, 0xc7, 0x0a, 0x0b, 0xff]);
        assert_eq!(a.to_string(), "04:52:c7:0a:0b:ff");
        assert_eq!("04-52-c7-0a-0b-ff".parse::<DeviceAddress>().unwrap(), a);
        for bad in ["", "04:52:c7:0a:0b", "04:52:c7:0a:0b:ff:00", "4:52:c7:0a:0b:ff", "zz:52:c7:0a:0b:ff", "+4:52:c7:0a:0b:ff"] {
            assert!(bad.parse::<DeviceAddress>().is_err(), "{bad}");
        }
    }

    #[test]
    fn kind_from_class_of_device() {
        assert_eq!(DeviceKind::from_major_class(0x04), DeviceKind::Audio);
        assert_eq!(DeviceKind::from_major_class(0x05), DeviceKind::Hid);
        assert_eq!(DeviceKind::from_major_class(0x01), DeviceKind::Other);
    }

    #[test]
    fn device_ids_are_stable_per_pair_and_resolve_by_enumeration() {
        let key = PairingKey([7; 32]);
        let ids = DeviceIds::new(&key);
        let again = DeviceIds::new(&PairingKey([7; 32]));
        let a: DeviceAddress = "00:00:00:00:00:01".parse().unwrap();
        let b: DeviceAddress = "00:00:00:00:00:02".parse().unwrap();
        assert_eq!(ids.id(a), again.id(a), "the same pair always gets the same id");
        assert_ne!(ids.id(a), ids.id(b));
        assert_ne!(ids.id(a), DeviceIds::new(&PairingKey([8; 32])).id(a), "another pair gets other ids");
        assert_ne!(ids.id(a), DeviceId([0; 16]));
        // Round trip through text; the text is hex, never an address.
        let text = ids.id(a).to_string();
        assert_eq!(text.len(), 32);
        assert_eq!(text.parse::<DeviceId>().unwrap(), ids.id(a));
        assert!(!text.contains(':'));
        assert!("00:00:00:00:00:01".parse::<DeviceId>().is_err());
        let list = vec![info("00:00:00:00:00:01", "K", false), info("00:00:00:00:00:02", "M", true)];
        assert_eq!(ids.resolve(&list, ids.id(b)).unwrap().name, "M");
        assert_eq!(ids.resolve(&list, DeviceId([9; 16])), None);
        let mut unpaired = info("00:00:00:00:00:03", "U", false);
        unpaired.paired = false;
        assert_eq!(ids.resolve(&[unpaired], ids.id("00:00:00:00:00:03".parse().unwrap())), None, "an unpaired device is nobody's");
    }

    #[test]
    fn a_list_is_sorted_bounded_and_never_shows_an_address() {
        let ids = DeviceIds::new(&PairingKey([7; 32]));
        let mut devices: Vec<DeviceInfo> = (1..=40).map(|i| info(&format!("00:00:00:00:00:{i:02x}"), &format!("Dev {i:02}"), false)).collect();
        devices.push(info("00:00:00:00:00:41", "", false));
        devices.push(info("00:00:00:00:00:42", "00:00:00:00:00:42", true));
        devices.push(info("00:00:00:00:00:43", "alpha", false));
        // An address as the name, in other spellings: bare hex, dotted,
        // dashed, upper case, padded.
        devices.push(info("00:00:00:00:00:44", "000000000044", false));
        devices.push(info("00:00:00:00:00:45", "00.00.00.00.00.45", false));
        devices.push(info("00:00:00:00:00:46", "00-00-00-00-00-46", false));
        devices.push(info("00:00:00:00:00:47", " 00:00:00:00:00:47 ", false));
        devices.push(info("00:00:00:00:00:48", "00:00:00:00:00:AB", false));
        devices.push(info("00:00:00:00:00:49", "DE AD BE EF 00 49", false));
        let list = DeviceEntry::list(&ids, &devices);
        assert_eq!(list.len(), MAX_LISTED_DEVICES);
        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(&names[..8], ["alpha", "Bluetooth device", "Bluetooth device", "Bluetooth device", "Bluetooth device", "Bluetooth device", "Bluetooth device", "Bluetooth device"]);
        assert!(names.iter().all(|n| !n.contains(':') && !n.contains('.')), "no spelling of an address is a name: {names:?}");
        assert!(list.iter().any(|d| d.name == "alpha"));
        assert!(list.windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase()));
        for entry in &list {
            assert!(entry.name.parse::<DeviceAddress>().is_err());
            assert_eq!(ids.resolve(&devices, entry.id).map(|d| shown_name(&d.name).to_owned()), Some(entry.name.clone()));
        }
        // Reading again gives the same list, so a peer can compare.
        assert_eq!(DeviceEntry::list(&ids, &devices), list);
    }

    #[test]
    fn find_by_address_exact_name_and_part() {
        let list = vec![info("00:00:00:00:00:01", "Magic Keyboard", true), info("00:00:00:00:00:02", "Magic Keyboard with Touch ID", false), info("00:00:00:00:00:03", "Magic Trackpad", false)];
        assert_eq!(find_device(&list, "00:00:00:00:00:03").unwrap().name, "Magic Trackpad");
        assert_eq!(find_device(&list, "magic keyboard").unwrap().address.0[5], 1);
        assert_eq!(find_device(&list, "touch").unwrap().address.0[5], 2);
        assert!(find_device(&list, "magic").unwrap_err().contains("matches 3"));
        assert!(find_device(&list, "mouse").is_err());
        assert!(find_device(&list, "00:00:00:00:00:09").is_err());
    }

    #[test]
    fn fake_follows_the_trait_contract() {
        let a: DeviceAddress = "00:00:00:00:00:01".parse().unwrap();
        let fake = FakeDevices::new([info("00:00:00:00:00:01", "K", false)]);
        assert_eq!(fake.disconnect(a), Err(DeviceError::NotConnected));
        fake.connect(a).unwrap();
        fake.connect(a).unwrap(); // already connected is success
        fake.disconnect(a).unwrap();
        assert!(!fake.is_connected(a));
    }

    #[test]
    fn dry_run_never_reaches_the_inner_control() {
        let a: DeviceAddress = "00:00:00:00:00:01".parse().unwrap();
        let dry = DryRunDevices::new(FakeDevices::new([info("00:00:00:00:00:01", "K", true)]));
        dry.disconnect(a).unwrap();
        dry.connect(a).unwrap();
        assert_eq!(dry.log(), vec!["disconnect 00:00:00:00:00:01", "connect 00:00:00:00:00:01"]);
        assert!(dry.inner.calls().is_empty());
        assert!(dry.device(a).unwrap().connected);
    }

    #[test]
    fn dry_run_refuses_what_the_real_call_would_refuse() {
        let a: DeviceAddress = "00:00:00:00:00:01".parse().unwrap();
        let mut unpaired = info("00:00:00:00:00:02", "U", false);
        unpaired.paired = false;
        let dry = DryRunDevices::new(FakeDevices::new([info("00:00:00:00:00:01", "K", false), unpaired.clone()]));
        assert_eq!(dry.disconnect(a), Err(DeviceError::NotConnected));
        assert_eq!(dry.connect(unpaired.address), Err(DeviceError::NotPaired));
        assert_eq!(dry.connect("00:00:00:00:00:09".parse().unwrap()), Err(DeviceError::Unknown));
        assert!(dry.log().is_empty());
    }
}

#[test]
fn an_address_is_recognized_in_every_spelling() {
    for spelled in ["04:43:1a:1b:2c:3f", "04-43-1a-1b-2c-3f", "04.43.1a.1b.2c.3f", "04431a1b2c3f", "04431A1B2C3F", " 04:43:1a:1b:2c:3f ", "04 43 1a 1b 2c 3f", "04.43.1A.1b.2C.3f"] {
        assert!(is_address(spelled), "{spelled}");
        assert_eq!(shown_name(spelled), "Bluetooth device");
    }
    for named in ["WH-1000XM5", "Magic Keyboard", "Dev 01", "Jabra Link 370", "04431a1b2c", "04431a1b2c3fa", "04:43:1a:1b:2c:3g", "", "  "] {
        assert!(!is_address(named), "{named}");
    }
    assert_eq!(shown_name("  WH-1000XM5 "), "WH-1000XM5");
    assert_eq!(shown_name(""), "Bluetooth device");
}
