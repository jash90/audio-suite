//! `peer-link`: handing Bluetooth devices over between the user's
//! computers (milestone M8, clean-room; see `docs/m8-spec.md`).
//!
//! The core is transport-agnostic and deterministic: no sockets, no clock
//! reads, no OS randomness. Time comes in as milliseconds, randomness
//! through [`Entropy`]. Platform adapters (keychain, IOBluetooth) live in
//! [`macos`] behind the `macos` feature; the blocking TCP shell (sessions,
//! the long-lived [`net::Node`], and the phone's [`net::Client`]) is in
//! `net` behind the `net` feature. The keychain store alone is in
//! [`keychain`] behind the `keychain` feature, which compiles on iOS too.

mod codec;
pub mod connection;
pub mod device;
pub mod discovery;
pub mod entropy;
pub mod frame;
pub mod handoff;
#[cfg(all(feature = "keychain", any(target_os = "macos", target_os = "ios")))]
pub mod keychain;
pub mod message;
pub mod pairing;
pub mod session;
pub mod store;
pub mod supervisor;

#[cfg(feature = "net")]
pub mod net;

#[cfg(all(feature = "macos", target_os = "macos"))]
pub mod macos;

pub use connection::{Connection, Event, Mode, Output};
pub use device::{DeviceAddress, DeviceControl, DeviceEntry, DeviceError, DeviceId, DeviceIds, DeviceInfo, DeviceKind};
pub use device::{is_address, shown_name};
pub use entropy::Entropy;
#[cfg(feature = "os-rng")]
pub use entropy::OsEntropy;
pub use message::{DeviceEvent, HandoffId, Message, Reason};
pub use store::{KeyStore, MemoryKeyStore, PairingKey, PeerRecord};

use std::fmt;

/// A peer's random 128-bit identity, created once per computer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub [u8; 16]);

impl PeerId {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn from_hex(s: &str) -> Result<Self, Error> {
        if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Malformed("peer id needs 32 hex digits"));
        }
        let mut out = [0u8; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| Error::Malformed("peer id is not hex"))?;
        }
        Ok(PeerId(out))
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.to_hex())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Bytes that do not decode.
    Malformed(&'static str),
    /// A message that is valid but not allowed now.
    Protocol(&'static str),
    /// The peer sent `Abort` with this reason.
    Aborted(Reason),
    /// We refused the peer with this reason (an `Abort` was queued).
    Refused(Reason),
    /// The pairing confirmation did not match: wrong code or an attacker.
    BadCode,
    /// The responder is not the peer the initiator meant to reach.
    UnexpectedPeer,
    /// A sealed record failed to open (tampered, replayed, reordered or
    /// reflected) or the sequence number ran out.
    Crypto(&'static str),
    /// The connection was already closed.
    Closed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Malformed(s) => write!(f, "malformed: {s}"),
            Error::Protocol(s) => write!(f, "protocol: {s}"),
            Error::Aborted(r) => write!(f, "peer aborted: {r}"),
            Error::Refused(r) => write!(f, "refused: {r}"),
            Error::BadCode => f.write_str("pairing failed: wrong code"),
            Error::UnexpectedPeer => f.write_str("the peer is not the one expected"),
            Error::Crypto(s) => write!(f, "record rejected: {s}"),
            Error::Closed => f.write_str("connection closed"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_hex_round_trip() {
        let id = PeerId([0xab; 16]);
        assert_eq!(PeerId::from_hex(&id.to_hex()).unwrap(), id);
        assert!(PeerId::from_hex("ab").is_err());
        assert!(PeerId::from_hex(&"zz".repeat(16)).is_err());
        assert!(PeerId::from_hex(&"é".repeat(16)).is_err());
    }
}
