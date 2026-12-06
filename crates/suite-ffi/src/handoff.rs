//! The phone handoff for the iOS app (`docs/phone-handoff.md`): the iPhone
//! as a `peer-link` client of one Mac.
//!
//! [`HandoffClient`] wraps `peer_link::net::Client`, which keeps the link
//! to the paired Mac up on a thread of its own (it dials again when the
//! link drops, as after iOS suspended the app). The app brings what the
//! platform does: the Bonjour browse (`NWBrowser`; the results go in as
//! [`HandoffFoundMac`]s and come back as parsed [`HandoffPeer`]s), the
//! pairing code the Mac shows, and what the user did (the headphones are
//! here: `report(got: true)`; gave up: `got: false`).
//!
//! The listener is called on the client's own thread; the app hops to its
//! UI thread itself. The requests return once they were sent; the Mac's
//! answers arrive as [`HandoffEvent`]s.
//!
//! Devices are named by the opaque id the Mac lists them under (32 hex
//! digits): a Bluetooth address never crosses the FFI.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;

use discovery::ServiceInstance;
use peer_link::device::{DeviceAddress, DeviceEntry, DeviceId, DeviceKind};
use peer_link::discovery::{parse_announcement, PEER_SERVICE_TYPE};
use peer_link::net::{Client, ClientConfig, ClientError, ClientEvent, ClientListener, ClientSnapshot, ConnectionState};
use peer_link::{HandoffId, PairingKey, Reason};

/// Implemented by the app.
#[uniffi::export(with_foreign)]
pub trait HandoffListener: Send + Sync {
    fn on_event(&self, event: HandoffEvent);
}

/// How the link to the Mac is.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffConnection {
    /// No Mac is paired with this phone.
    NotPaired,
    /// The paired Mac was not found on the network: there is nothing to dial.
    NotFound,
    /// Reaching the Mac (dialing, or waiting to dial again).
    Connecting,
    /// A session is up. Below version 2 the Mac cannot list, release or
    /// connect devices: its app needs an update.
    Online { version: u8 },
    /// The Mac refused the session: it no longer knows this phone. Pair
    /// again (or forget the Mac here).
    Forgotten,
}

/// A device as the Mac lists it. `id` is the opaque id the requests name it
/// by; there is no address in it.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffDevice {
    /// 32 hex digits.
    pub id: String,
    /// Never empty, never an address ("Bluetooth device" when the Mac has no name for it).
    pub name: String,
    pub kind: HandoffDeviceKind,
    /// Connected to the Mac when the list was made.
    pub connected: bool,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffDeviceKind {
    /// Headphones, speakers.
    Audio,
    /// Keyboards, mice.
    Hid,
    Other,
}

/// What happened to a request on the Mac (`docs/phone-handoff.md`, section 4.1).
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffDeviceEvent {
    /// The Mac let the device go and keeps it away for a while.
    Released,
    /// The device came back to the Mac and was sent away again.
    KeptAway,
    /// The hold-off is over (final): the Mac no longer keeps it away.
    HoldOffEnded,
    /// After a give-up: connected on the Mac again (final).
    BackOnMac,
    /// After a give-up: connected nowhere (final).
    Nowhere,
    /// The answer to a take-back (final).
    Connected,
    /// The request failed; `reason` says why (final).
    Failed,
}

/// Why the Mac refused or a request failed.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffReason {
    /// The device is not connected on the Mac.
    NotHolder,
    /// Another request works on the device, or the id was used before.
    Busy,
    /// The Mac's Bluetooth call failed.
    DeviceError,
    Timeout,
    /// Both sides started a handoff of the same device.
    Conflict,
    NotPaired,
    Cancelled,
    VersionMismatch,
    BadCode,
    /// No pairing window is open on the Mac.
    NotPairing,
    ProtocolError,
    /// The Mac knows no device with that id (the list is out of date).
    UnknownDevice,
}

impl From<Reason> for HandoffReason {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::NotHolder => HandoffReason::NotHolder,
            Reason::Busy => HandoffReason::Busy,
            Reason::DeviceError => HandoffReason::DeviceError,
            Reason::Timeout => HandoffReason::Timeout,
            Reason::Conflict => HandoffReason::Conflict,
            Reason::NotPaired => HandoffReason::NotPaired,
            Reason::Cancelled => HandoffReason::Cancelled,
            Reason::VersionMismatch => HandoffReason::VersionMismatch,
            Reason::BadCode => HandoffReason::BadCode,
            Reason::NotPairing => HandoffReason::NotPairing,
            Reason::ProtocolError => HandoffReason::ProtocolError,
            Reason::UnknownDevice => HandoffReason::UnknownDevice,
        }
    }
}

impl From<peer_link::DeviceEvent> for HandoffDeviceEvent {
    fn from(event: peer_link::DeviceEvent) -> Self {
        use peer_link::DeviceEvent as E;
        match event {
            E::Released => HandoffDeviceEvent::Released,
            E::KeptAway => HandoffDeviceEvent::KeptAway,
            E::HoldOffEnded => HandoffDeviceEvent::HoldOffEnded,
            E::BackOnMac => HandoffDeviceEvent::BackOnMac,
            E::Nowhere => HandoffDeviceEvent::Nowhere,
            E::Connected => HandoffDeviceEvent::Connected,
            E::Failed => HandoffDeviceEvent::Failed,
        }
    }
}

impl From<DeviceKind> for HandoffDeviceKind {
    fn from(kind: DeviceKind) -> Self {
        match kind {
            DeviceKind::Audio => HandoffDeviceKind::Audio,
            DeviceKind::Hid => HandoffDeviceKind::Hid,
            DeviceKind::Other => HandoffDeviceKind::Other,
        }
    }
}

impl From<DeviceEntry> for HandoffDevice {
    fn from(device: DeviceEntry) -> Self {
        HandoffDevice {
            id: device.id.to_hex(),
            name: device.name,
            kind: device.kind.into(),
            connected: device.connected,
        }
    }
}

/// What the client tells the app.
#[allow(clippy::large_enum_variant)]
#[derive(uniffi::Enum, Clone, Debug, PartialEq)]
pub enum HandoffEvent {
    /// The link to the Mac changed state.
    Connection { state: HandoffConnection },
    /// The Mac's device list (the answer to [`HandoffClient::list`]). With
    /// a `problem` the Mac could not read its devices and `devices` is
    /// empty.
    Devices { problem: Option<HandoffReason>, devices: Vec<HandoffDevice> },
    /// What happened to a release or a take-back on the Mac. `request` is
    /// the id the call returned, `device` the device's id.
    DeviceEvent { request: String, device: String, event: HandoffDeviceEvent, reason: Option<HandoffReason> },
    /// The Mac did not answer a list in time (it may be unable to read its
    /// devices); ask again.
    ListUnanswered,
    /// The Mac did not answer a release or a take-back in time, or the
    /// link went down before its answer. It may still run there: its
    /// events, if any, follow.
    RequestUnanswered { request: String, device: String },
}

/// The paired Mac.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffMac {
    /// Its peer id, 32 hex digits.
    pub id: String,
    pub name: String,
}

/// Everything the screen shows, read in one go.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffSnapshot {
    pub connection: HandoffConnection,
    pub mac: Option<HandoffMac>,
    /// The last list the Mac sent (empty before the first).
    pub devices: Vec<HandoffDevice>,
    /// Why the Mac could not read its devices, as it said.
    pub devices_problem: Option<HandoffReason>,
    /// The last error of a dial or a session, for the details.
    pub last_error: Option<String>,
}

/// One `key=value` of a Bonjour TXT record.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffTxtEntry {
    pub key: String,
    pub value: String,
}

/// A Mac the app's browser found advertising the peer service.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffFoundMac {
    /// The Bonjour instance name.
    pub instance_name: String,
    /// The TXT record as the browser gave it.
    pub txt: Vec<HandoffTxtEntry>,
    /// IP literals the app resolved the service to (may be empty).
    pub addresses: Vec<String>,
    pub port: u16,
}

/// A found Mac whose TXT record is a peer announcement
/// (`peer_link::discovery::parse_announcement`): its id and protocol
/// version. The record is a hint only; the session proves identity.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HandoffPeer {
    /// 32 hex digits.
    pub id: String,
    /// The Bonjour instance name.
    pub name: String,
    pub version: u8,
    /// The Mac shows a pairing code now.
    pub pairing: bool,
    pub addresses: Vec<String>,
    pub port: u16,
}

/// Errors of the handoff client.
#[derive(uniffi::Error, Clone, Debug, PartialEq)]
pub enum HandoffError {
    /// The client was stopped.
    Stopped,
    /// No Mac is paired with this phone.
    NotPaired,
    /// No session to the Mac came up in time.
    NotConnected,
    /// The Mac did not answer the requests ahead of this one in time: it
    /// was not sent.
    TimedOut,
    /// Too many requests at once.
    Busy,
    /// The pairing code is not six digits.
    BadCodeText,
    /// A device or request id is not 32 hex digits.
    BadId,
    /// The phone handoff needs the keychain: not on this platform.
    Unsupported,
    /// The session speaks a protocol version without the phone handoff.
    NeedsUpdate { version: u8 },
    /// The Mac, or the protocol, refused (the wrong code, no pairing window, a Mac that forgot this phone).
    Refused { reason: HandoffReason },
    /// The Mac could not be reached, or the link failed.
    Unreachable { message: String },
    /// The keychain failed.
    Store { message: String },
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandoffError::Stopped => f.write_str("the handoff client was stopped"),
            HandoffError::NotPaired => f.write_str("no Mac is paired with this phone"),
            HandoffError::NotConnected => f.write_str("the Mac is not reachable"),
            HandoffError::TimedOut => f.write_str("the request was not sent in time: the Mac is slow to answer"),
            HandoffError::Busy => f.write_str("too many requests at once"),
            HandoffError::BadCodeText => f.write_str("the code is six digits"),
            HandoffError::BadId => f.write_str("not a device or request id"),
            HandoffError::Unsupported => f.write_str("the phone handoff is not supported on this platform"),
            HandoffError::NeedsUpdate { version } => {
                write!(f, "the Mac speaks protocol version {version}; version 2 is needed for the phone handoff")
            }
            HandoffError::Refused { reason } => write!(f, "the Mac refused: {reason:?}"),
            HandoffError::Unreachable { message } => f.write_str(message),
            HandoffError::Store { message } => write!(f, "keychain: {message}"),
        }
    }
}

impl std::error::Error for HandoffError {}

impl From<ClientError> for HandoffError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Stopped | ClientError::OnEventThread => HandoffError::Stopped,
            ClientError::NotPaired => HandoffError::NotPaired,
            ClientError::NotConnected => HandoffError::NotConnected,
            ClientError::TimedOut => HandoffError::TimedOut,
            ClientError::NeedsUpdate { version } => HandoffError::NeedsUpdate { version },
            ClientError::Busy => HandoffError::Busy,
            ClientError::BadCodeText => HandoffError::BadCodeText,
            ClientError::Refused(reason) => HandoffError::Refused { reason: reason.into() },
            ClientError::Unreachable(message) => HandoffError::Unreachable { message },
            ClientError::Store(message) => HandoffError::Store { message },
        }
    }
}

impl From<ClientEvent> for HandoffEvent {
    fn from(event: ClientEvent) -> Self {
        match event {
            ClientEvent::State(ConnectionState::NotPaired) => {
                HandoffEvent::Connection { state: HandoffConnection::NotPaired }
            }
            ClientEvent::State(ConnectionState::NotFound) => {
                HandoffEvent::Connection { state: HandoffConnection::NotFound }
            }
            ClientEvent::State(ConnectionState::Connecting) => {
                HandoffEvent::Connection { state: HandoffConnection::Connecting }
            }
            ClientEvent::State(ConnectionState::Online { version }) => {
                HandoffEvent::Connection { state: HandoffConnection::Online { version } }
            }
            ClientEvent::State(ConnectionState::Forgotten) => {
                HandoffEvent::Connection { state: HandoffConnection::Forgotten }
            }
            ClientEvent::Devices { problem, devices } => HandoffEvent::Devices {
                problem: problem.map(Into::into),
                devices: devices.into_iter().map(Into::into).collect(),
            },
            ClientEvent::DeviceEvent { id, device, event, reason } => HandoffEvent::DeviceEvent {
                request: id.to_hex(),
                device: device.to_hex(),
                event: event.into(),
                reason: reason.map(Into::into),
            },
            ClientEvent::Unanswered(peer_link::net::Request::List) => HandoffEvent::ListUnanswered,
            ClientEvent::Unanswered(
                peer_link::net::Request::Release { id, device } | peer_link::net::Request::TakeBack { id, device },
            ) => HandoffEvent::RequestUnanswered { request: id.to_hex(), device: device.to_hex() },
        }
    }
}

impl From<ClientSnapshot> for HandoffSnapshot {
    fn from(snapshot: ClientSnapshot) -> Self {
        HandoffSnapshot {
            connection: match snapshot.link {
                ConnectionState::NotPaired => HandoffConnection::NotPaired,
                ConnectionState::NotFound => HandoffConnection::NotFound,
                ConnectionState::Connecting => HandoffConnection::Connecting,
                ConnectionState::Online { version } => HandoffConnection::Online { version },
                ConnectionState::Forgotten => HandoffConnection::Forgotten,
            },
            mac: snapshot.mac.map(|mac| HandoffMac { id: mac.id.to_hex(), name: mac.name }),
            devices: snapshot.devices.into_iter().map(Into::into).collect(),
            devices_problem: snapshot.devices_problem.map(Into::into),
            last_error: snapshot.last_error,
        }
    }
}

/// Forwards the client's events to the app's listener.
struct Relay {
    listener: Arc<dyn HandoffListener>,
}

impl ClientListener for Relay {
    fn on_event(&self, event: ClientEvent) {
        self.listener.on_event(event.into());
    }
}

/// The Bonjour service type of a Mac's peer-link node, for the app's browser.
#[uniffi::export]
pub fn handoff_service_type() -> String {
    PEER_SERVICE_TYPE.to_owned()
}

/// Reads the browse results: those whose TXT record is a peer announcement,
/// one per Mac (a Mac seen on several interfaces is one), sorted by name,
/// its addresses IPv4 first. A result without a valid record (not a Mac of
/// this app, or an old build) is left out.
#[uniffi::export]
pub fn handoff_peers(found: Vec<HandoffFoundMac>) -> Vec<HandoffPeer> {
    let mut peers: Vec<HandoffPeer> = Vec::new();
    for found in found {
        let mut addresses: Vec<IpAddr> = found.addresses.iter().filter_map(|a| IpAddr::from_str(a).ok()).collect();
        // Dialed in this order, each with its connect timeout: the LAN's
        // IPv4 first, then IPv6.
        addresses.sort_by_key(|a| matches!(a, IpAddr::V6(_)));
        let instance = ServiceInstance {
            service_type: PEER_SERVICE_TYPE.to_owned(),
            instance_name: found.instance_name,
            host_name: String::new(),
            addresses,
            port: found.port,
            txt: found.txt.into_iter().map(|e| (e.key, e.value)).collect(),
        };
        let Some(announcement) = parse_announcement(&instance) else { continue };
        let peer = HandoffPeer {
            id: announcement.id.to_hex(),
            name: announcement.instance_name,
            version: announcement.version,
            pairing: announcement.pairing,
            addresses: announcement.addresses.iter().map(ToString::to_string).collect(),
            port: announcement.port,
        };
        if peers.iter().any(|p| p.id == peer.id) {
            continue;
        }
        peers.push(peer);
    }
    peers.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    peers
}

/// `id:port` of a peer, as the client dials it.
fn sockets(peer: &HandoffPeer) -> Result<Vec<SocketAddr>, HandoffError> {
    let mut out = Vec::new();
    for address in &peer.addresses {
        let ip = IpAddr::from_str(address)
            .map_err(|_| HandoffError::Unreachable { message: format!("not an address: {address}") })?;
        out.push(SocketAddr::new(ip, peer.port));
    }
    if out.is_empty() {
        return Err(HandoffError::Unreachable { message: "the Mac's address is not known yet".into() });
    }
    Ok(out)
}

/// The id a Mac paired under `key` gives the device at Bluetooth
/// `address` (`aa:bb:cc:dd:ee:ff`, any case), or `None` for anything else.
fn device_id_for_address(key: &PairingKey, address: &str) -> Option<String> {
    let address = DeviceAddress::from_str(address).ok()?;
    Some(DeviceId::derive(key, address).to_hex())
}

fn device_id(hex: &str) -> Result<DeviceId, HandoffError> {
    DeviceId::from_str(hex).map_err(|_| HandoffError::BadId)
}

fn request_id(hex: &str) -> Result<HandoffId, HandoffError> {
    HandoffId::from_str(hex).map_err(|_| HandoffError::BadId)
}

/// The iPhone's link to one Mac for the phone handoff. Start it once (at
/// the app's start); it keeps the link up while the app runs, and tells
/// the listener what happens. `stop` ends it (also when the last reference
/// goes).
#[derive(uniffi::Object)]
pub struct HandoffClient {
    client: Client,
}

impl HandoffClient {
    /// A client over an existing configuration (the tests give it an
    /// in-memory key store; `start` gives it the keychain).
    pub fn with_config(cfg: ClientConfig, listener: Arc<dyn HandoffListener>) -> Result<Self, HandoffError> {
        let client = Client::start(cfg, Some(Arc::new(Relay { listener })))
            .map_err(|message| HandoffError::Store { message })?;
        Ok(HandoffClient { client })
    }
}

/// The client as the app has it: this phone's identity and pairing keys
/// in the keychain, and the OS random number generator.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn platform_config(name: String) -> Result<ClientConfig, HandoffError> {
    use peer_link::connection::LocalPeer;
    use peer_link::keychain::KeychainStore;
    use peer_link::net::BoxedEntropy;
    use peer_link::store::{local_id_or_create, StoreError};
    use peer_link::OsEntropy;

    let store = std::sync::Arc::new(KeychainStore::system());
    let id =
        local_id_or_create(&*store, &mut OsEntropy).map_err(|StoreError(message)| HandoffError::Store { message })?;
    Ok(ClientConfig::new(store, LocalPeer::new(id, name), Arc::new(|| Box::new(OsEntropy) as BoxedEntropy)))
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn platform_config(_name: String) -> Result<ClientConfig, HandoffError> {
    Err(HandoffError::Unsupported)
}

#[uniffi::export]
impl HandoffClient {
    /// Starts the client with this phone's identity and pairing keys in
    /// the keychain. `name` is what the Mac lists this phone under.
    #[uniffi::constructor]
    pub fn start(name: String, listener: Arc<dyn HandoffListener>) -> Result<Arc<Self>, HandoffError> {
        Ok(Arc::new(Self::with_config(platform_config(name)?, listener)?))
    }

    /// The paired Mac, if any.
    pub fn mac(&self) -> Option<HandoffMac> {
        self.client.mac().map(|mac| HandoffMac { id: mac.id.to_hex(), name: mac.name })
    }

    /// Everything the screen shows, as it is now.
    pub fn snapshot(&self) -> HandoffSnapshot {
        self.client.snapshot().into()
    }

    /// What the browser finds ([`handoff_peers`] of its results). The
    /// paired Mac is dialed at the addresses of the peer with its id; is
    /// it not among them, the link is "not found" once it drops.
    pub fn set_peers(&self, peers: Vec<HandoffPeer>) {
        let Some(mac) = self.client.mac() else { return };
        let addresses =
            peers.iter().filter(|p| p.id == mac.id.to_hex()).filter_map(|p| sockets(p).ok()).flatten().collect();
        self.client.set_addresses(addresses);
    }

    /// Pairs with the Mac `peer` names, with the code it shows (blocks for
    /// the handshake; call it off the UI thread). A Mac paired before is
    /// replaced: a phone has one Mac.
    pub fn pair(&self, peer: HandoffPeer, code: String) -> Result<HandoffMac, HandoffError> {
        let record = self.client.pair(&sockets(&peer)?, &code).map_err(HandoffError::from)?;
        Ok(HandoffMac { id: record.id.to_hex(), name: record.name })
    }

    /// Removes the paired Mac and closes the link.
    pub fn forget(&self) -> Result<(), HandoffError> {
        self.client.forget().map_err(HandoffError::from)
    }

    /// Asks for the Mac's devices: the answer is a `Devices` event.
    pub fn list(&self) -> Result<(), HandoffError> {
        self.client.list_devices().map_err(HandoffError::from)
    }

    /// "Move to iPhone": the Mac lets `device` go and keeps it away for a
    /// while. Returns the request's id, which its events name.
    pub fn release(&self, device: String) -> Result<String, HandoffError> {
        let id = self.client.release(device_id(&device)?).map_err(HandoffError::from)?;
        Ok(id.to_hex())
    }

    /// How the release `request` ended on this phone: `got` is true when
    /// the headphones are the audio route (moved), false when the user
    /// gave up (the Mac connects them again).
    pub fn report(&self, request: String, device: String, got: bool) -> Result<(), HandoffError> {
        self.client.report(request_id(&request)?, device_id(&device)?, got).map_err(HandoffError::from)
    }

    /// The id the paired Mac gives the headphones at Bluetooth `address`
    /// (`aa:bb:cc:dd:ee:ff`, as an audio route port's UID begins): how the
    /// phone knows them on its route whatever it names them. `None`
    /// without a Mac or for a malformed address.
    pub fn device_id_for(&self, address: String) -> Option<String> {
        device_id_for_address(&self.client.mac()?.key, &address)
    }

    /// "Back on the Mac": the Mac connects `device` there. Returns the
    /// request's id.
    pub fn take_back(&self, device: String) -> Result<String, HandoffError> {
        let id = self.client.take_back(device_id(&device)?).map_err(HandoffError::from)?;
        Ok(id.to_hex())
    }

    /// The app came back from the background: the link may have been
    /// closed meanwhile; probe it and dial again when the Mac does not answer.
    pub fn wake(&self) {
        self.client.wake();
    }

    /// Ends the client: the link is closed and later calls fail with
    /// `Stopped`. Idempotent.
    pub fn stop(&self) {
        self.client.shutdown();
    }
}

impl Drop for HandoffClient {
    fn drop(&mut self) {
        self.client.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_derives_the_macs_device_id_from_a_route_address() {
        let key = PairingKey([5; 32]);
        let address = DeviceAddress([0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]);
        let mac_side = peer_link::device::DeviceIds::new(&key).id(address).to_hex();
        assert_eq!(device_id_for_address(&key, "A0:B1:C2:D3:E4:F5").as_deref(), Some(mac_side.as_str()));
        assert_eq!(device_id_for_address(&key, "a0-b1-c2-d3-e4-f5").as_deref(), Some(mac_side.as_str()));
        // Another key (another pair) gives another id; junk gives none.
        assert_ne!(device_id_for_address(&PairingKey([6; 32]), "a0:b1:c2:d3:e4:f5").as_deref(), Some(mac_side.as_str()));
        assert_eq!(device_id_for_address(&key, "Speaker"), None);
    }

    fn found(name: &str, txt: &[(&str, &str)], addresses: &[&str], port: u16) -> HandoffFoundMac {
        HandoffFoundMac {
            instance_name: name.to_owned(),
            txt: txt.iter().map(|(k, v)| HandoffTxtEntry { key: (*k).to_owned(), value: (*v).to_owned() }).collect(),
            addresses: addresses.iter().map(|a| (*a).to_owned()).collect(),
            port,
        }
    }

    fn id(byte: u8) -> String {
        peer_link::PeerId([byte; 16]).to_hex()
    }

    #[test]
    fn peers_come_from_valid_announcements_one_per_mac_sorted_by_name() {
        let found = vec![
            found("Studio", &[("v", "2"), ("id", &id(0x20))], &["192.0.2.7"], 50123),
            found(
                "Laptop",
                &[("v", "2"), ("id", &id(0x10)), ("pair", "1")],
                &["fe80::1", "192.0.2.5", "not an address"],
                50400,
            ),
            // The same Mac on another interface: one peer.
            found("Laptop", &[("v", "2"), ("id", &id(0x10))], &["192.0.2.6"], 50400),
            // Not a peer of this app, and a build without an id.
            found("Printer", &[("v", "2")], &["192.0.2.9"], 515),
            found("Old", &[("id", &id(0x30))], &["192.0.2.9"], 515),
            found("Bad version", &[("v", "x"), ("id", &id(0x40))], &["192.0.2.9"], 515),
        ];
        let peers = handoff_peers(found);
        assert_eq!(peers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["Laptop", "Studio"]);
        assert_eq!(peers[0].id, id(0x10));
        assert!(peers[0].pairing);
        assert_eq!(peers[0].version, 2);
        assert_eq!(
            (peers[0].port, peers[0].addresses.clone()),
            (50400, vec!["192.0.2.5".to_owned(), "fe80::1".to_owned()])
        );
        assert_eq!(peers[1].addresses, vec!["192.0.2.7"]);
        assert!(!peers[1].pairing);
        assert_eq!(handoff_service_type(), "_audiosuite-peer._tcp");
    }

    #[test]
    fn events_and_errors_translate() {
        let devices = vec![DeviceEntry {
            id: DeviceId([1; 16]),
            name: "Test Headphones".into(),
            kind: DeviceKind::Audio,
            connected: true,
        }];
        assert_eq!(
            HandoffEvent::from(ClientEvent::Devices { problem: None, devices: devices.clone() }),
            HandoffEvent::Devices {
                problem: None,
                devices: vec![HandoffDevice {
                    id: DeviceId([1; 16]).to_hex(),
                    name: "Test Headphones".into(),
                    kind: HandoffDeviceKind::Audio,
                    connected: true
                }]
            }
        );
        assert_eq!(
            HandoffEvent::from(ClientEvent::Devices { problem: Some(Reason::DeviceError), devices: vec![] }),
            HandoffEvent::Devices { problem: Some(HandoffReason::DeviceError), devices: vec![] }
        );
        let request = HandoffId([2; 16]);
        assert_eq!(
            HandoffEvent::from(ClientEvent::DeviceEvent {
                id: request,
                device: DeviceId([1; 16]),
                event: peer_link::DeviceEvent::Failed,
                reason: Some(Reason::Busy)
            }),
            HandoffEvent::DeviceEvent {
                request: request.to_hex(),
                device: DeviceId([1; 16]).to_hex(),
                event: HandoffDeviceEvent::Failed,
                reason: Some(HandoffReason::Busy)
            }
        );
        assert_eq!(
            HandoffEvent::from(ClientEvent::Unanswered(peer_link::net::Request::TakeBack {
                id: request,
                device: DeviceId([1; 16])
            })),
            HandoffEvent::RequestUnanswered { request: request.to_hex(), device: DeviceId([1; 16]).to_hex() }
        );
        assert_eq!(
            HandoffEvent::from(ClientEvent::Unanswered(peer_link::net::Request::List)),
            HandoffEvent::ListUnanswered
        );
        assert_eq!(
            HandoffEvent::from(ClientEvent::State(ConnectionState::Online { version: 1 })),
            HandoffEvent::Connection { state: HandoffConnection::Online { version: 1 } }
        );
        assert_eq!(
            HandoffError::from(ClientError::Refused(Reason::NotPairing)),
            HandoffError::Refused { reason: HandoffReason::NotPairing }
        );
        assert_eq!(
            HandoffError::from(ClientError::NeedsUpdate { version: 1 }),
            HandoffError::NeedsUpdate { version: 1 }
        );
        assert!(!HandoffError::NeedsUpdate { version: 1 }.to_string().is_empty());
        assert_eq!(HandoffError::from(ClientError::TimedOut), HandoffError::TimedOut);
        assert!(!HandoffError::TimedOut.to_string().is_empty());
    }

    #[test]
    fn ids_are_checked_before_anything_is_sent() {
        assert!(matches!(device_id("zz"), Err(HandoffError::BadId)));
        assert!(matches!(request_id("0102"), Err(HandoffError::BadId)));
        assert!(device_id(&DeviceId([7; 16]).to_hex()).is_ok());
        assert_eq!(
            sockets(&HandoffPeer {
                id: id(1),
                name: "Mac".into(),
                version: 2,
                pairing: false,
                addresses: vec![],
                port: 1
            }),
            Err(HandoffError::Unreachable { message: "the Mac's address is not known yet".into() })
        );
        assert!(matches!(
            sockets(&HandoffPeer {
                id: id(1),
                name: "Mac".into(),
                version: 2,
                pairing: false,
                addresses: vec!["x".into()],
                port: 1
            }),
            Err(HandoffError::Unreachable { message: _ })
        ));
    }
}
