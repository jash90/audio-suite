//! `peer-link` messages, version 1 (`docs/m8-spec.md`, section 4.4).

use crate::codec::{Reader, Writer};
use crate::device::{DeviceAddress, DeviceKind};
use crate::{Error, PeerId};

/// Highest protocol version this build speaks.
pub const PROTOCOL_VERSION: u8 = 1;
/// Lowest protocol version this build accepts.
pub const MIN_PROTOCOL_VERSION: u8 = 1;
/// Longest peer name in bytes.
pub const MAX_NAME_BYTES: usize = 255;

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
        };
        f.write_str(text)
    }
}

/// A 128-bit handoff id, unique per handoff attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandoffId(pub [u8; 16]);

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
    Bye,
}

impl Message {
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
            0x7f => Message::Bye,
            _ => return Err(Error::Malformed("unknown message")),
        };
        r.finish()?;
        Ok(message)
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

    fn all_messages() -> Vec<Message> {
        let id = HandoffId([7; 16]);
        let address = DeviceAddress([0x04, 0x52, 0xc7, 1, 2, 3]);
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
