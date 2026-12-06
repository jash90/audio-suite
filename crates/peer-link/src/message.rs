//! `peer-link` messages: version 1 (`docs/m8-spec.md`, section 4.4) and
//! the version 2 additions for moving devices to a peer that cannot
//! connect them itself (`docs/phone-handoff.md`, section 5).

use crate::codec::{Reader, Writer};
use crate::device::{DeviceAddress, DeviceEntry, DeviceId, DeviceKind};
use crate::{Error, PeerId};

/// Highest protocol version this build speaks.
pub const PROTOCOL_VERSION: u8 = 2;
/// Lowest protocol version this build accepts.
pub const MIN_PROTOCOL_VERSION: u8 = 1;
/// The version that introduced the device-list, release and take-back
/// messages. A version 1 session never carries them.
pub const PHONE_HANDOFF_VERSION: u8 = 2;
/// Longest peer name in bytes.
pub const MAX_NAME_BYTES: usize = 255;
/// Devices in one `Devices` message; the rest of a longer list is left
/// out. 32 entries of the longest name stay under the 16 KiB record limit.
pub const MAX_LISTED_DEVICES: usize = 32;

/// Length of the SPAKE2 message on the Ed25519 group (side byte + point).
pub const SPAKE_MESSAGE_BYTES: usize = 33;

/// What a connection is for; chosen by the initiator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Pair,
    Session,
}

impl Purpose {
    fn code(self) -> u8 {
        match self {
            Purpose::Pair => 1,
            Purpose::Session => 2,
        }
    }
    fn from_code(code: u8) -> Result<Self, Error> {
        match code {
            1 => Ok(Purpose::Pair),
            2 => Ok(Purpose::Session),
            _ => Err(Error::Malformed("unknown purpose")),
        }
    }
}

/// Why something was refused, cancelled or aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NotHolder,
    Busy,
    DeviceError,
    Timeout,
    Conflict,
    NotPaired,
    Cancelled,
    VersionMismatch,
    BadCode,
    NotPairing,
    ProtocolError,
    /// The device id names no paired device (version 2 messages only).
    UnknownDevice,
}

impl Reason {
    pub fn code(self) -> u8 {
        match self {
            Reason::NotHolder => 1,
            Reason::Busy => 2,
            Reason::DeviceError => 3,
            Reason::Timeout => 4,
            Reason::Conflict => 5,
            Reason::NotPaired => 6,
            Reason::Cancelled => 7,
            Reason::VersionMismatch => 8,
            Reason::BadCode => 9,
            Reason::NotPairing => 10,
            Reason::ProtocolError => 11,
            Reason::UnknownDevice => 12,
        }
    }
    pub fn from_code(code: u8) -> Result<Self, Error> {
        Ok(match code {
            1 => Reason::NotHolder,
            2 => Reason::Busy,
            3 => Reason::DeviceError,
            4 => Reason::Timeout,
            5 => Reason::Conflict,
            6 => Reason::NotPaired,
            7 => Reason::Cancelled,
            8 => Reason::VersionMismatch,
            9 => Reason::BadCode,
            10 => Reason::NotPairing,
            11 => Reason::ProtocolError,
            12 => Reason::UnknownDevice,
            _ => return Err(Error::Malformed("unknown reason")),
        })
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Reason::NotHolder => "the device is not connected there",
            Reason::Busy => "busy with another handoff",
            Reason::DeviceError => "the Bluetooth call failed",
            Reason::Timeout => "timed out",
            Reason::Conflict => "both sides started a handoff of the same device",
            Reason::NotPaired => "not paired",
            Reason::Cancelled => "cancelled",
            Reason::VersionMismatch => "no common protocol version",
            Reason::BadCode => "wrong pairing code",
            Reason::NotPairing => "no pairing window is open",
            Reason::ProtocolError => "protocol error",
            Reason::UnknownDevice => "no paired device has that id",
        };
        f.write_str(text)
    }
}

/// A 128-bit handoff id, unique per handoff attempt.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandoffId(pub [u8; 16]);

/// The first four bytes in hex: enough to follow one handoff through a log.
impl std::fmt::Debug for HandoffId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HandoffId(")?;
        for byte in &self.0[..4] {
            write!(f, "{byte:02x}")?;
        }
        write!(f, ")")
    }
}

impl HandoffId {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// 32 hex digits (as [`HandoffId::to_hex`] prints them, and as a peer or
/// a UI hands them back).
impl std::str::FromStr for HandoffId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Malformed("request id needs 32 hex digits"));
        }
        let mut out = [0u8; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| Error::Malformed("request id is not hex"))?;
        }
        Ok(HandoffId(out))
    }
}

/// What happened to a request on the computer that serves it. `Failed`
/// carries a [`Reason`]; the others do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    /// Released: disconnected here, and kept away for a while.
    Released,
    /// It came back here during the hold-off and was disconnected again.
    KeptAway,
    /// The hold-off is over; this computer no longer keeps it away.
    HoldOffEnded,
    /// Connected here again (after the peer gave up, or because it asked).
    BackOnMac,
    /// The peer gave up and reconnecting here failed: it may be connected
    /// nowhere.
    Nowhere,
    /// The answer to `ConnectThere`: it is connected here.
    Connected,
    /// The request failed.
    Failed,
}

impl DeviceEvent {
    pub fn code(self) -> u8 {
        match self {
            DeviceEvent::Released => 1,
            DeviceEvent::KeptAway => 2,
            DeviceEvent::HoldOffEnded => 3,
            DeviceEvent::BackOnMac => 4,
            DeviceEvent::Nowhere => 5,
            DeviceEvent::Connected => 6,
            DeviceEvent::Failed => 7,
        }
    }
    pub fn from_code(code: u8) -> Result<Self, Error> {
        Ok(match code {
            1 => DeviceEvent::Released,
            2 => DeviceEvent::KeptAway,
            3 => DeviceEvent::HoldOffEnded,
            4 => DeviceEvent::BackOnMac,
            5 => DeviceEvent::Nowhere,
            6 => DeviceEvent::Connected,
            7 => DeviceEvent::Failed,
            _ => return Err(Error::Malformed("unknown device event")),
        })
    }
}

/// Plain handoff messages, sent before keys exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlainMessage {
    Hello { min_version: u8, max_version: u8, purpose: Purpose, peer_id: PeerId, nonce: [u8; 32] },
    PairMessage { spake: [u8; SPAKE_MESSAGE_BYTES] },
    PairConfirm { mac: [u8; 32] },
    Abort { reason: Reason },
}

impl PlainMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            PlainMessage::Hello { min_version, max_version, purpose, peer_id, nonce } => {
                w.u8(0x01).u8(*min_version).u8(*max_version).u8(purpose.code()).bytes(&peer_id.0).bytes(nonce);
            }
            PlainMessage::PairMessage { spake } => {
                w.u8(0x02).bytes(spake);
            }
            PlainMessage::PairConfirm { mac } => {
                w.u8(0x03).bytes(mac);
            }
            PlainMessage::Abort { reason } => {
                w.u8(0x04).u8(reason.code());
            }
        }
        w.buf
    }

    pub fn decode(data: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(data);
        let message = match r.u8()? {
            0x01 => PlainMessage::Hello {
                min_version: r.u8()?,
                max_version: r.u8()?,
                purpose: Purpose::from_code(r.u8()?)?,
                peer_id: PeerId(r.array()?),
                nonce: r.array()?,
            },
            0x02 => PlainMessage::PairMessage { spake: r.array()? },
            0x03 => PlainMessage::PairConfirm { mac: r.array()? },
            0x04 => PlainMessage::Abort { reason: Reason::from_code(r.u8()?)? },
            _ => return Err(Error::Malformed("unknown plain message")),
        };
        r.finish()?;
        Ok(message)
    }
}

/// Messages inside sealed records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    PeerInfo { name: String },
    Ping { token: u64 },
    Pong { token: u64 },
    DeviceQuery { address: DeviceAddress },
    DeviceState { address: DeviceAddress, paired: bool, connected: bool },
    TakeRequest { id: HandoffId, address: DeviceAddress, kind: DeviceKind },
    GiveOffer { id: HandoffId, address: DeviceAddress, kind: DeviceKind },
    Ready { id: HandoffId },
    Released { id: HandoffId },
    Refused { id: HandoffId, reason: Reason },
    Taken { id: HandoffId },
    TakeFailed { id: HandoffId, reason: Reason },
    Cancel { id: HandoffId, reason: Reason },
    // Version 2 (`docs/phone-handoff.md`, section 5).
    /// "Send me your paired devices."
    DeviceList,
    /// The answer: this computer's paired devices by opaque id.
    Devices { problem: Option<Reason>, devices: Vec<DeviceEntry> },
    /// "Disconnect this here; I will take it." The id is the requester's.
    ReleaseToMe { id: HandoffId, device: DeviceId },
    /// How the release ended on the peer: it has the device, or it gave up.
    ReleaseReport { id: HandoffId, device: DeviceId, got: bool },
    /// "Connect this here."
    ConnectThere { id: HandoffId, device: DeviceId },
    /// An answer, or a later change, about an earlier request.
    DeviceEvent { id: HandoffId, device: DeviceId, event: DeviceEvent, reason: Option<Reason> },
    /// "Is this device paired with you, and connected there?" The
    /// id-version of `DeviceQuery`, so that no address crosses a version
    /// 2 session.
    DeviceWhere { device: DeviceId },
    /// The answer to `DeviceWhere`.
    DeviceThere { device: DeviceId, paired: bool, connected: bool },
    Bye,
}

impl Message {
    /// The protocol version that introduced this message. Sending or
    /// receiving it in an older session is a protocol error.
    pub fn since_version(&self) -> u8 {
        match self {
            Message::DeviceList
            | Message::Devices { .. }
            | Message::ReleaseToMe { .. }
            | Message::ReleaseReport { .. }
            | Message::ConnectThere { .. }
            | Message::DeviceEvent { .. }
            | Message::DeviceWhere { .. }
            | Message::DeviceThere { .. } => PHONE_HANDOFF_VERSION,
            _ => 1,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Message::PeerInfo { name } => {
                w.u8(0x10).str(truncate_name(name));
            }
            Message::Ping { token } => {
                w.u8(0x11).u64(*token);
            }
            Message::Pong { token } => {
                w.u8(0x12).u64(*token);
            }
            Message::DeviceQuery { address } => {
                w.u8(0x20).bytes(&address.0);
            }
            Message::DeviceState { address, paired, connected } => {
                w.u8(0x21).bytes(&address.0).u8(*paired as u8).u8(*connected as u8);
            }
            Message::TakeRequest { id, address, kind } => {
                w.u8(0x30).bytes(&id.0).bytes(&address.0).u8(kind.code());
            }
            Message::GiveOffer { id, address, kind } => {
                w.u8(0x31).bytes(&id.0).bytes(&address.0).u8(kind.code());
            }
            Message::Ready { id } => {
                w.u8(0x32).bytes(&id.0);
            }
            Message::Released { id } => {
                w.u8(0x33).bytes(&id.0);
            }
            Message::Refused { id, reason } => {
                w.u8(0x34).bytes(&id.0).u8(reason.code());
            }
            Message::Taken { id } => {
                w.u8(0x35).bytes(&id.0);
            }
            Message::TakeFailed { id, reason } => {
                w.u8(0x36).bytes(&id.0).u8(reason.code());
            }
            Message::Cancel { id, reason } => {
                w.u8(0x37).bytes(&id.0).u8(reason.code());
            }
            Message::DeviceList => {
                w.u8(0x40);
            }
            Message::Devices { problem, devices } => {
                w.u8(0x41).u8(problem.map_or(0, Reason::code)).u8(devices.len().min(MAX_LISTED_DEVICES) as u8);
                for d in devices.iter().take(MAX_LISTED_DEVICES) {
                    w.bytes(&d.id.0).u8(d.kind.code()).u8(d.connected as u8).str(truncate_name(&d.name));
                }
            }
            Message::ReleaseToMe { id, device } => {
                w.u8(0x42).bytes(&id.0).bytes(&device.0);
            }
            Message::ReleaseReport { id, device, got } => {
                w.u8(0x43).bytes(&id.0).bytes(&device.0).u8(*got as u8);
            }
            Message::ConnectThere { id, device } => {
                w.u8(0x44).bytes(&id.0).bytes(&device.0);
            }
            Message::DeviceEvent { id, device, event, reason } => {
                w.u8(0x45).bytes(&id.0).bytes(&device.0).u8(event.code()).u8(reason.map_or(0, Reason::code));
            }
            Message::DeviceWhere { device } => {
                w.u8(0x46).bytes(&device.0);
            }
            Message::DeviceThere { device, paired, connected } => {
                w.u8(0x47).bytes(&device.0).u8(*paired as u8).u8(*connected as u8);
            }
            Message::Bye => {
                w.u8(0x7f);
            }
        }
        w.buf
    }

    pub fn decode(data: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(data);
        let flag = |v: u8| match v {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Malformed("flag is not 0 or 1")),
        };
        let message = match r.u8()? {
            0x10 => Message::PeerInfo { name: r.str(MAX_NAME_BYTES)? },
            0x11 => Message::Ping { token: r.u64()? },
            0x12 => Message::Pong { token: r.u64()? },
            0x20 => Message::DeviceQuery { address: DeviceAddress(r.array()?) },
            0x21 => Message::DeviceState {
                address: DeviceAddress(r.array()?),
                paired: flag(r.u8()?)?,
                connected: flag(r.u8()?)?,
            },
            0x30 => Message::TakeRequest {
                id: HandoffId(r.array()?),
                address: DeviceAddress(r.array()?),
                kind: DeviceKind::from_code(r.u8()?)?,
            },
            0x31 => Message::GiveOffer {
                id: HandoffId(r.array()?),
                address: DeviceAddress(r.array()?),
                kind: DeviceKind::from_code(r.u8()?)?,
            },
            0x32 => Message::Ready { id: HandoffId(r.array()?) },
            0x33 => Message::Released { id: HandoffId(r.array()?) },
            0x34 => Message::Refused { id: HandoffId(r.array()?), reason: Reason::from_code(r.u8()?)? },
            0x35 => Message::Taken { id: HandoffId(r.array()?) },
            0x36 => Message::TakeFailed { id: HandoffId(r.array()?), reason: Reason::from_code(r.u8()?)? },
            0x37 => Message::Cancel { id: HandoffId(r.array()?), reason: Reason::from_code(r.u8()?)? },
            0x40 => Message::DeviceList,
            0x41 => {
                let problem = optional_reason(r.u8()?)?;
                let count = r.u8()? as usize;
                if count > MAX_LISTED_DEVICES {
                    return Err(Error::Malformed("too many devices in a list"));
                }
                let mut devices = Vec::with_capacity(count);
                for _ in 0..count {
                    devices.push(DeviceEntry {
                        id: DeviceId(r.array()?),
                        kind: DeviceKind::from_code(r.u8()?)?,
                        connected: flag(r.u8()?)?,
                        name: r.str(MAX_NAME_BYTES)?,
                    });
                }
                if problem.is_some() && !devices.is_empty() {
                    return Err(Error::Malformed("bad device list"));
                }
                Message::Devices { problem, devices }
            }
            0x42 => Message::ReleaseToMe { id: HandoffId(r.array()?), device: DeviceId(r.array()?) },
            0x43 => Message::ReleaseReport { id: HandoffId(r.array()?), device: DeviceId(r.array()?), got: flag(r.u8()?)? },
            0x44 => Message::ConnectThere { id: HandoffId(r.array()?), device: DeviceId(r.array()?) },
            0x45 => {
                let id = HandoffId(r.array()?);
                let device = DeviceId(r.array()?);
                let event = DeviceEvent::from_code(r.u8()?)?;
                let reason = optional_reason(r.u8()?)?;
                if event == DeviceEvent::Failed {
                    if reason.is_none() {
                        return Err(Error::Malformed("a failed event needs a reason"));
                    }
                } else if reason.is_some() {
                    return Err(Error::Malformed("only a failed event carries a reason"));
                }
                Message::DeviceEvent { id, device, event, reason }
            }
            0x46 => Message::DeviceWhere { device: DeviceId(r.array()?) },
            0x47 => Message::DeviceThere { device: DeviceId(r.array()?), paired: flag(r.u8()?)?, connected: flag(r.u8()?)? },
            0x7f => Message::Bye,
            _ => return Err(Error::Malformed("unknown message")),
        };
        r.finish()?;
        Ok(message)
    }
}

/// `0` is no reason; anything else must be a known code.
fn optional_reason(code: u8) -> Result<Option<Reason>, Error> {
    if code == 0 {
        Ok(None)
    } else {
        Reason::from_code(code).map(Some)
    }
}

/// Cuts a name to [`MAX_NAME_BYTES`] on a character boundary.
pub fn truncate_name(name: &str) -> &str {
    if name.len() <= MAX_NAME_BYTES {
        return name;
    }
    let mut end = MAX_NAME_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_ids_round_trip_through_text() {
        let id = HandoffId([0x00, 0x0f, 0xa0, 0xff, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(id.to_hex().parse::<HandoffId>().unwrap(), id);
        assert_eq!(id.to_hex(), "000fa0ff0102030405060708090a0b0c");
        for bad in ["", "00", "zz".repeat(16).as_str(), "0".repeat(31).as_str(), "0".repeat(33).as_str(), "é0".repeat(16).as_str()] {
            assert!(bad.parse::<HandoffId>().is_err(), "{bad}");
        }
    }

    fn all_messages() -> Vec<Message> {
        let id = HandoffId([7; 16]);
        let address = DeviceAddress([0x04, 0x52, 0xc7, 1, 2, 3]);
        let device = DeviceId([0xab; 16]);
        let entry = |name: &str| DeviceEntry { id: device, name: name.into(), kind: DeviceKind::Audio, connected: true };
        vec![
            Message::PeerInfo { name: "Studio Mac".into() },
            Message::Ping { token: 42 },
            Message::Pong { token: u64::MAX },
            Message::DeviceQuery { address },
            Message::DeviceState { address, paired: true, connected: false },
            Message::TakeRequest { id, address, kind: DeviceKind::Hid },
            Message::GiveOffer { id, address, kind: DeviceKind::Audio },
            Message::Ready { id },
            Message::Released { id },
            Message::Refused { id, reason: Reason::NotHolder },
            Message::Taken { id },
            Message::TakeFailed { id, reason: Reason::Timeout },
            Message::Cancel { id, reason: Reason::Cancelled },
            Message::DeviceList,
            Message::Devices { problem: None, devices: vec![entry("Test Headphones"), entry("Déck speaker")] },
            Message::Devices { problem: Some(Reason::DeviceError), devices: vec![] },
            Message::ReleaseToMe { id, device },
            Message::ReleaseReport { id, device, got: false },
            Message::ConnectThere { id, device },
            Message::DeviceEvent { id, device, event: DeviceEvent::KeptAway, reason: None },
            Message::DeviceEvent { id, device, event: DeviceEvent::Failed, reason: Some(Reason::UnknownDevice) },
            Message::DeviceWhere { device },
            Message::DeviceThere { device, paired: true, connected: false },
            Message::Bye,
        ]
    }

    #[test]
    fn sealed_messages_round_trip() {
        for m in all_messages() {
            assert_eq!(Message::decode(&m.encode()).unwrap(), m);
        }
    }

    #[test]
    fn the_device_messages_need_version_2() {
        for m in all_messages() {
            let expected = if matches!(m, Message::DeviceList | Message::Devices { .. } | Message::ReleaseToMe { .. } | Message::ReleaseReport { .. } | Message::ConnectThere { .. } | Message::DeviceEvent { .. } | Message::DeviceWhere { .. } | Message::DeviceThere { .. }) {
                PHONE_HANDOFF_VERSION
            } else {
                1
            };
            assert_eq!(m.since_version(), expected, "{m:?}");
        }
    }

    #[test]
    fn a_device_list_is_bounded_and_events_carry_what_they_need() {
        let long = (0..40).map(|i| DeviceEntry { id: DeviceId([i as u8; 16]), name: "x".into(), kind: DeviceKind::Other, connected: false }).collect();
        let cut = Message::decode(&Message::Devices { problem: None, devices: long }.encode()).unwrap();
        assert!(matches!(cut, Message::Devices { problem: None, ref devices } if devices.len() == MAX_LISTED_DEVICES));
        // Too many entries on the wire.
        let mut w = Writer::new();
        w.u8(0x41).u8(0).u8(33);
        for _ in 0..33 {
            w.bytes(&[0; 16]).u8(1).u8(0).str("");
        }
        assert!(Message::decode(&w.buf).is_err());
        // A problem together with devices, a flag that is not 0 or 1, a
        // failed event without a reason, a reason on another event.
        let mut w = Writer::new();
        w.u8(0x41).u8(3).u8(1).bytes(&[0; 16]).u8(1).u8(0).str("");
        assert!(Message::decode(&w.buf).is_err());
        let with = |code: u8, ids: usize, tail: &[u8]| {
            let mut v = vec![code];
            v.extend(std::iter::repeat_n(0, ids));
            v.extend_from_slice(tail);
            v
        };
        assert!(Message::decode(&with(0x43, 32, &[2])).is_err(), "a flag that is not 0 or 1");
        assert!(Message::decode(&with(0x45, 32, &[7, 0])).is_err(), "a failed event needs a reason");
        assert!(Message::decode(&with(0x45, 32, &[1, 3])).is_err(), "only a failed event carries a reason");
        assert!(Message::decode(&with(0x45, 32, &[9, 0])).is_err(), "an unknown event");
        assert!(Message::decode(&[0x41, 99, 0]).is_err(), "an unknown problem");
    }

    #[test]
    fn plain_messages_round_trip() {
        let list = [
            PlainMessage::Hello {
                min_version: 1,
                max_version: 3,
                purpose: Purpose::Session,
                peer_id: PeerId([9; 16]),
                nonce: [5; 32],
            },
            PlainMessage::PairMessage { spake: [0x41; 33] },
            PlainMessage::PairConfirm { mac: [1; 32] },
            PlainMessage::Abort { reason: Reason::BadCode },
        ];
        for m in list {
            assert_eq!(PlainMessage::decode(&m.encode()).unwrap(), m);
        }
    }

    #[test]
    fn truncated_trailing_and_unknown_are_rejected() {
        for m in all_messages() {
            let bytes = m.encode();
            for cut in 0..bytes.len() {
                assert!(Message::decode(&bytes[..cut]).is_err(), "{m:?} cut at {cut}");
            }
            let mut long = bytes.clone();
            long.push(0);
            assert!(Message::decode(&long).is_err());
        }
        assert!(Message::decode(&[0x55]).is_err());
        assert!(PlainMessage::decode(&[0x10]).is_err());
        // Bad flag, bad kind, bad reason.
        assert!(Message::decode(&[0x21, 0, 0, 0, 0, 0, 0, 2, 0]).is_err());
        let mut take = Message::TakeRequest { id: HandoffId([0; 16]), address: DeviceAddress([0; 6]), kind: DeviceKind::Hid }.encode();
        *take.last_mut().unwrap() = 99;
        assert!(Message::decode(&take).is_err());
        assert!(Message::decode(&[0x34, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn names_are_bounded_on_char_boundaries() {
        let long = "é".repeat(200); // 400 bytes
        let cut = truncate_name(&long).to_owned();
        assert!(cut.len() <= MAX_NAME_BYTES && cut.chars().all(|c| c == 'é'));
        let decoded = Message::decode(&Message::PeerInfo { name: long.clone() }.encode()).unwrap();
        assert_eq!(decoded, Message::PeerInfo { name: cut });
        // A name longer than the limit on the wire is refused.
        let mut w = Writer::new();
        w.u8(0x10).str(&"a".repeat(300));
        assert!(Message::decode(&w.buf).is_err());
        // Invalid UTF-8.
        assert!(Message::decode(&[0x10, 0, 1, 0xff]).is_err());
    }
}
