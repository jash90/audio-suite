//! The receiver's 16-byte keepalive ("MABK" + flags + zeros), sent back to
//! the sender on the audio path (its liveness signal). Port of Swift
//! `ReceiverKeepalive` (`StreamProfile.swift`).
//!
//! ```text
//! offset size field
//!    0    4  magic "MABK" = 4D 41 42 4B
//!    4    1  flags (bit 0 = expensive path)
//!    5   11  zero on encode; not checked on decode
//! ```

/// Flags carried in byte 4 of a keepalive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeepaliveFlags(pub u8);

impl KeepaliveFlags {
    pub const NONE: Self = Self(0);
    /// The phone's network path is expensive (cellular / hotspot).
    pub const EXPENSIVE_PATH: Self = Self(1 << 0);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for KeepaliveFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Encoder / decoder of the receiver keepalive.
pub struct ReceiverKeepalive;

impl ReceiverKeepalive {
    /// Exact size of a keepalive datagram.
    pub const LENGTH: usize = 16;
    /// ASCII "MABK".
    pub const MAGIC: [u8; 4] = [0x4D, 0x41, 0x42, 0x4B];

    /// The 16 keepalive bytes for `flags` (no allocation).
    pub fn encode(flags: KeepaliveFlags) -> [u8; Self::LENGTH] {
        let mut data = [0u8; Self::LENGTH];
        data[..Self::MAGIC.len()].copy_from_slice(&Self::MAGIC);
        data[Self::MAGIC.len()] = flags.0;
        data
    }

    /// The flags of a keepalive; `None` when `data` is not one (not exactly
    /// 16 bytes, or not starting with "MABK"). Like Swift, bytes 5...15 are
    /// not checked and every flag bit is kept.
    pub fn decode(data: &[u8]) -> Option<KeepaliveFlags> {
        if data.len() != Self::LENGTH || data[..Self::MAGIC.len()] != Self::MAGIC {
            return None;
        }
        Some(KeepaliveFlags(data[Self::MAGIC.len()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_bytes_are_not_checked() {
        let mut data = ReceiverKeepalive::encode(KeepaliveFlags::NONE);
        data[15] = 0xFF;
        data[4] = 0x82;
        assert_eq!(ReceiverKeepalive::decode(&data), Some(KeepaliveFlags(0x82)));
    }

    #[test]
    fn longer_datagram_is_not_a_keepalive() {
        let mut data = ReceiverKeepalive::encode(KeepaliveFlags::EXPENSIVE_PATH).to_vec();
        data.push(0);
        assert_eq!(ReceiverKeepalive::decode(&data), None);
    }
}
