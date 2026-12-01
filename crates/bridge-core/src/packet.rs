//! Audio wire format: `AudioPacket` (one frame) and `AudioDatagram` (one UDP
//! datagram, version 6). Port of Swift `AudioPacket.swift`; the layout is
//! documented in `docs/protocol.md`.

use crate::format::AudioFormat;
use std::collections::HashSet;
use std::fmt;

/// Audio codecs carried in the datagram header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AudioCodec {
    /// Uncompressed 16-bit PCM samples (interleaved stereo, little-endian).
    Pcm16 = 0,
    /// One Opus packet (one CELT frame, CBR) per entry.
    Opus = 1,
}

impl AudioCodec {
    pub fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Pcm16),
            1 => Some(Self::Opus),
            _ => None,
        }
    }
}

/// Transport profile marked in every datagram (bit 7 of header byte 6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StreamProfile {
    #[default]
    Lan = 0,
    Wan = 1,
}

/// Per-frame flags (4 bits on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AudioPacketFlags(pub u8);

impl AudioPacketFlags {
    pub const NONE: Self = Self(0);
    /// The sender's stream restarted: the receiver resets its jitter buffer
    /// before buffering this packet.
    pub const DISCONTINUITY: Self = Self(1 << 0);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

/// Errors thrown while decoding a datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPacketError {
    /// Fewer than `AudioDatagram::HEADER_SIZE` bytes.
    TooShort,
    /// The leading magic value is not "MABA".
    BadMagic,
    /// A protocol version this build cannot parse.
    UnsupportedVersion(u8),
    /// A codec identifier outside the known cases.
    UnknownCodec(u8),
    /// Truncated entry, trailing bytes, repeated offset, no entries, or
    /// reserved bits set.
    MalformedEntries,
    /// `AudioPacket::decode` was given a redundancy-only datagram.
    NoPrimaryFrame,
}

impl fmt::Display for AudioPacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for AudioPacketError {}

/// One audio frame: what the jitter buffer stores and plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioPacket {
    pub codec: AudioCodec,
    pub flags: AudioPacketFlags,
    /// Wrapping frame sequence number (counts 5 ms slots).
    pub sequence: u32,
    /// Index of the first sample of this frame in the sender's stream.
    pub sample_time: u64,
    pub payload: Vec<u8>,
    /// A redundant copy (an entry at an offset >= the primary count).
    pub is_redundant: bool,
    /// 5 ms slots this frame covers (1, 2 or 4).
    pub frame_slots: usize,
    /// Sender side: what redundant copies carry instead of `payload`.
    pub copy_payload: Option<Vec<u8>>,
    /// Receiver side: this redundant copy carries a low-rate encoding.
    pub is_low_rate_copy: bool,
}

impl AudioPacket {
    pub const HEADER_SIZE: usize = AudioDatagram::HEADER_SIZE;
    pub const MAGIC: u32 = AudioDatagram::MAGIC;
    pub const VERSION: u8 = AudioDatagram::VERSION;

    /// A primary, single-slot frame with no flags.
    pub fn new(codec: AudioCodec, sequence: u32, sample_time: u64, payload: Vec<u8>) -> Self {
        Self {
            codec,
            flags: AudioPacketFlags::NONE,
            sequence,
            sample_time,
            payload,
            is_redundant: false,
            frame_slots: 1,
            copy_payload: None,
            is_low_rate_copy: false,
        }
    }

    pub fn with_flags(mut self, flags: AudioPacketFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Wire encoding of a datagram that carries only this frame.
    pub fn encoded(&self) -> Vec<u8> {
        AudioDatagram::with_primary(self, &[], 0).encoded()
    }

    /// Decodes a datagram and returns its primary frame.
    pub fn decode(data: &[u8]) -> Result<AudioPacket, AudioPacketError> {
        let datagram = AudioDatagram::decode(data)?;
        datagram
            .packets()
            .into_iter()
            .find(|p| !p.is_redundant)
            .ok_or(AudioPacketError::NoPrimaryFrame)
    }
}

/// One entry of a datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatagramEntry {
    /// Frames back from the reference sequence (0 = the reference frame).
    pub offset: u8,
    pub payload: Vec<u8>,
    /// 5 ms slots the frame covers (1, 2 or 4).
    pub frame_slots: usize,
    /// A copy from the sender's low-rate encoder.
    pub low_rate: bool,
}

impl DatagramEntry {
    pub fn new(offset: u8, payload: Vec<u8>) -> Self {
        Self { offset, payload, frame_slots: 1, low_rate: false }
    }

    /// A primary entry for `packet`.
    pub fn primary(packet: &AudioPacket, reference: u32) -> Self {
        Self {
            offset: AudioDatagram::offset_of(packet, reference),
            payload: packet.payload.clone(),
            frame_slots: packet.frame_slots,
            low_rate: false,
        }
    }

    /// A redundant-copy entry for `packet`: its low-rate payload when it has one.
    pub fn copy(packet: &AudioPacket, reference: u32) -> Self {
        Self {
            offset: AudioDatagram::offset_of(packet, reference),
            payload: packet.copy_payload.clone().unwrap_or_else(|| packet.payload.clone()),
            frame_slots: packet.frame_slots,
            low_rate: packet.copy_payload.is_some() || packet.is_low_rate_copy,
        }
    }
}

/// One UDP datagram: a fixed 24-byte big-endian header followed by one or
/// more codec frames (version 6). See `docs/protocol.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDatagram {
    pub codec: AudioCodec,
    /// Flags of the oldest primary frame.
    pub flags: AudioPacketFlags,
    pub sequence: u32,
    pub sample_time: u64,
    /// Tag of the sending source (FNV-1a of its id), 0 = untagged.
    pub source: u32,
    /// Entries with an offset below this are primaries (1...8).
    pub primary_count: usize,
    pub profile: StreamProfile,
    pub entries: Vec<DatagramEntry>,
}

impl AudioDatagram {
    pub const HEADER_SIZE: usize = 24;
    /// Per-entry header: offset (1) + length (2).
    pub const ENTRY_HEADER_SIZE: usize = 3;
    /// ASCII "MABA".
    pub const MAGIC: u32 = 0x4D41_4241;
    pub const VERSION: u8 = 6;
    /// Largest entry payload the 11-bit length field can carry.
    pub const MAX_ENTRY_PAYLOAD_BYTES: usize = 0x07FF;
    pub const MAX_PRIMARY_COUNT: usize = 8;

    const LENGTH_MASK: u16 = 0x07FF;
    const SLOTS_SHIFT: u16 = 13;
    const SLOTS_MASK: u16 = 0x6000;
    const LOW_RATE_BIT: u16 = 0x8000;
    const RESERVED_MASK: u16 = 0x1800;
    const FRAME_FLAGS_MASK: u8 = 0x0F;
    const PRIMARY_COUNT_SHIFT: u8 = 4;
    const PRIMARY_COUNT_MASK: u8 = 0x70;
    const PROFILE_BIT: u8 = 0x80;

    /// Whether the datagram carries at least one primary frame.
    pub fn has_primary(&self) -> bool {
        self.entries.iter().any(|e| (e.offset as usize) < self.primary_count)
    }

    /// A datagram whose reference is `primary`, carrying it at offset 0
    /// followed by `redundant` copies (each 1...255 frames earlier).
    pub fn with_primary(primary: &AudioPacket, redundant: &[AudioPacket], source: u32) -> Self {
        Self::with_primaries(std::slice::from_ref(primary), redundant, source, StreamProfile::Lan)
    }

    /// A datagram carrying consecutive `primaries` (oldest first; the newest
    /// is the reference) followed by `redundant` copies. Flags come from the
    /// oldest primary.
    pub fn with_primaries(
        primaries: &[AudioPacket],
        redundant: &[AudioPacket],
        source: u32,
        profile: StreamProfile,
    ) -> Self {
        assert!((1..=Self::MAX_PRIMARY_COUNT).contains(&primaries.len()), "1...8 primaries");
        let reference = &primaries[primaries.len() - 1];
        let mut entries: Vec<DatagramEntry> =
            primaries.iter().rev().map(|p| DatagramEntry::primary(p, reference.sequence)).collect();
        entries.extend(redundant.iter().map(|p| DatagramEntry::copy(p, reference.sequence)));
        Self {
            codec: reference.codec,
            flags: primaries[0].flags,
            sequence: reference.sequence,
            sample_time: reference.sample_time,
            source,
            primary_count: primaries.len(),
            profile,
            entries,
        }
    }

    /// Back offset of `packet` relative to `reference`.
    pub fn offset_of(packet: &AudioPacket, reference: u32) -> u8 {
        let distance = reference.wrapping_sub(packet.sequence);
        assert!(distance <= u8::MAX as u32, "redundant frame too far back");
        distance as u8
    }

    /// Encoded size of a datagram with entries of these payload sizes.
    pub fn encoded_size(payload_sizes: impl IntoIterator<Item = usize>) -> usize {
        payload_sizes.into_iter().fold(Self::HEADER_SIZE, |acc, s| acc + Self::ENTRY_HEADER_SIZE + s)
    }

    /// The frames carried: primaries oldest first, then redundant copies in
    /// entry order. Flags go to the oldest primary only.
    pub fn packets(&self) -> Vec<AudioPacket> {
        let oldest_primary = (self.primary_count - 1) as u8;
        let make = |entry: &DatagramEntry| {
            let offset = entry.offset as u32;
            let redundant = entry.offset as usize >= self.primary_count;
            AudioPacket {
                codec: self.codec,
                flags: if entry.offset == oldest_primary { self.flags } else { AudioPacketFlags::NONE },
                sequence: self.sequence.wrapping_sub(offset),
                sample_time: self
                    .sample_time
                    .wrapping_sub(offset as u64 * AudioFormat::SAMPLES_PER_FRAME as u64),
                payload: entry.payload.clone(),
                is_redundant: redundant,
                frame_slots: entry.frame_slots,
                copy_payload: None,
                is_low_rate_copy: entry.low_rate && redundant,
            }
        };
        let mut primaries: Vec<&DatagramEntry> =
            self.entries.iter().filter(|e| (e.offset as usize) < self.primary_count).collect();
        // Swift's `sorted` is not guaranteed stable, but offsets are unique.
        primaries.sort_by_key(|e| std::cmp::Reverse(e.offset));
        let copies = self.entries.iter().filter(|e| e.offset as usize >= self.primary_count);
        primaries.into_iter().chain(copies).map(make).collect()
    }

    /// Big-endian wire encoding. Panics on an invalid datagram (no entries,
    /// more than 255, primary count outside 1...8, oversized payload, frame
    /// duration other than 1/2/4 slots) — the Swift `precondition`s.
    pub fn encoded(&self) -> Vec<u8> {
        assert!(!self.entries.is_empty() && self.entries.len() <= u8::MAX as usize, "1...255 entries");
        assert!((1..=Self::MAX_PRIMARY_COUNT).contains(&self.primary_count), "1...8 primaries");
        let mut data =
            Vec::with_capacity(Self::encoded_size(self.entries.iter().map(|e| e.payload.len())));
        data.extend_from_slice(&Self::MAGIC.to_be_bytes());
        data.push(Self::VERSION);
        data.push(self.codec as u8);
        data.push(
            (self.flags.0 & Self::FRAME_FLAGS_MASK)
                | (((self.primary_count - 1) as u8) << Self::PRIMARY_COUNT_SHIFT)
                | if self.profile == StreamProfile::Wan { Self::PROFILE_BIT } else { 0 },
        );
        data.push(self.entries.len() as u8);
        data.extend_from_slice(&self.sequence.to_be_bytes());
        data.extend_from_slice(&self.sample_time.to_be_bytes());
        data.extend_from_slice(&self.source.to_be_bytes());
        for entry in &self.entries {
            assert!(entry.payload.len() <= Self::MAX_ENTRY_PAYLOAD_BYTES, "entry payload too large");
            assert!(
                matches!(entry.frame_slots, 1 | 2 | 4),
                "frame duration must be 1, 2 or 4 slots"
            );
            let slots_code = entry.frame_slots.trailing_zeros() as u16;
            let field = entry.payload.len() as u16
                | (slots_code << Self::SLOTS_SHIFT)
                | if entry.low_rate { Self::LOW_RATE_BIT } else { 0 };
            data.push(entry.offset);
            data.extend_from_slice(&field.to_be_bytes());
            data.extend_from_slice(&entry.payload);
        }
        data
    }

    /// Decodes a datagram.
    pub fn decode(data: &[u8]) -> Result<AudioDatagram, AudioPacketError> {
        if data.len() < Self::HEADER_SIZE {
            return Err(AudioPacketError::TooShort);
        }
        let read32 = |o: usize| u32::from_be_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        if read32(0) != Self::MAGIC {
            return Err(AudioPacketError::BadMagic);
        }
        let version = data[4];
        if version != Self::VERSION {
            return Err(AudioPacketError::UnsupportedVersion(version));
        }
        let codec = AudioCodec::from_raw(data[5]).ok_or(AudioPacketError::UnknownCodec(data[5]))?;
        let flags_byte = data[6];
        let flags = AudioPacketFlags(flags_byte & Self::FRAME_FLAGS_MASK);
        let primary_count =
            ((flags_byte & Self::PRIMARY_COUNT_MASK) >> Self::PRIMARY_COUNT_SHIFT) as usize + 1;
        let profile =
            if flags_byte & Self::PROFILE_BIT != 0 { StreamProfile::Wan } else { StreamProfile::Lan };
        let entry_count = data[7] as usize;
        let sequence = read32(8);
        let sample_time = (read32(12) as u64) << 32 | read32(16) as u64;
        let source = read32(20);

        if entry_count == 0 {
            return Err(AudioPacketError::MalformedEntries);
        }
        let mut entries = Vec::with_capacity(entry_count);
        let mut cursor = Self::HEADER_SIZE;
        let mut seen = HashSet::with_capacity(entry_count);
        for _ in 0..entry_count {
            if data.len() - cursor < Self::ENTRY_HEADER_SIZE {
                return Err(AudioPacketError::MalformedEntries);
            }
            let offset = data[cursor];
            let field = u16::from_be_bytes([data[cursor + 1], data[cursor + 2]]);
            let length = (field & Self::LENGTH_MASK) as usize;
            let slots_code = (field & Self::SLOTS_MASK) >> Self::SLOTS_SHIFT;
            cursor += Self::ENTRY_HEADER_SIZE;
            if field & Self::RESERVED_MASK != 0
                || slots_code > 2
                || data.len() - cursor < length
                || !seen.insert(offset)
            {
                return Err(AudioPacketError::MalformedEntries);
            }
            entries.push(DatagramEntry {
                offset,
                payload: data[cursor..cursor + length].to_vec(),
                frame_slots: 1 << slots_code,
                low_rate: field & Self::LOW_RATE_BIT != 0,
            });
            cursor += length;
        }
        if cursor != data.len() {
            return Err(AudioPacketError::MalformedEntries);
        }
        Ok(AudioDatagram { codec, flags, sequence, sample_time, source, primary_count, profile, entries })
    }
}

/// RFC 1982 serial-number arithmetic: true when `a` follows `b`, correct
/// across the `u32::MAX -> 0` wrap-around.
pub fn sequence_is_after(a: u32, b: u32) -> bool {
    a != b && (a.wrapping_sub(b) as i32) > 0
}

/// FNV-1a tag a source stamps into its datagrams (Swift `SourceTag.make`).
/// Never 0 (0 = untagged). Lowercases ASCII like Swift's `lowercased()` does
/// for the UUID strings it is used with.
pub fn source_tag(source_id: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for byte in source_id.to_lowercase().bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

#[cfg(test)]
mod tests {
    //! Port of `AudioPacketTests.swift`.
    use super::*;

    fn reference_packet() -> AudioPacket {
        AudioPacket::new(AudioCodec::Opus, 0xDEAD_BEEF, 0x1122_3344_5566_7788, vec![0xAA, 0xBB])
            .with_flags(AudioPacketFlags::DISCONTINUITY)
    }

    #[test]
    fn round_trip_preserves_fields() {
        for (codec, flags) in [
            (AudioCodec::Pcm16, AudioPacketFlags::NONE),
            (AudioCodec::Opus, AudioPacketFlags::DISCONTINUITY),
        ] {
            let packet = AudioPacket::new(codec, 0x0102_0304, 480, vec![0x00, 0x01, 0xFE, 0xFF])
                .with_flags(flags);
            assert_eq!(AudioPacket::decode(&packet.encoded()).unwrap(), packet);
        }
    }

    #[test]
    fn round_trip_extremes() {
        let packet = AudioPacket::new(AudioCodec::Pcm16, u32::MAX, u64::MAX, vec![]);
        let decoded = AudioPacket::decode(&packet.encoded()).unwrap();
        assert_eq!(decoded, packet);
        assert_eq!(
            decoded.encoded().len(),
            AudioPacket::HEADER_SIZE + AudioDatagram::ENTRY_HEADER_SIZE
        );
    }

    #[test]
    fn decode_accepts_offset_slice() {
        let packet = reference_packet();
        let mut frame = vec![0u8, 1, 2, 3, 4, 5, 6];
        frame.extend(packet.encoded());
        assert_eq!(AudioPacket::decode(&frame[7..]).unwrap(), packet);
    }

    #[test]
    fn decode_rejects_too_short() {
        assert_eq!(AudioPacket::decode(&[]), Err(AudioPacketError::TooShort));
        assert_eq!(
            AudioPacket::decode(&reference_packet().encoded()[..19]),
            Err(AudioPacketError::TooShort)
        );
    }

    #[test]
    fn decode_rejects_bad_magic() {
        let mut bytes = reference_packet().encoded();
        bytes[0] ^= 0xFF;
        assert_eq!(AudioPacket::decode(&bytes), Err(AudioPacketError::BadMagic));
    }

    #[test]
    fn decode_rejects_unsupported_version() {
        let mut bytes = reference_packet().encoded();
        bytes[4] = 1;
        assert_eq!(AudioPacket::decode(&bytes), Err(AudioPacketError::UnsupportedVersion(1)));
    }

    #[test]
    fn decode_rejects_unknown_codec() {
        let mut bytes = reference_packet().encoded();
        bytes[5] = 0x7F;
        assert_eq!(AudioPacket::decode(&bytes), Err(AudioPacketError::UnknownCodec(0x7F)));
    }

    #[test]
    fn encoded_header_is_byte_exact() {
        assert_eq!(
            reference_packet().encoded(),
            vec![
                0x4D, 0x41, 0x42, 0x41, // magic
                0x06, // version
                0x01, // opus
                0x01, // discontinuity, one primary, LAN
                0x01, // one entry
                0xDE, 0xAD, 0xBE, 0xEF, // sequence
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, // sampleTime
                0x00, 0x00, 0x00, 0x00, // source
                0x00, 0x00, 0x02, // entry offset 0, length 2
                0xAA, 0xBB,
            ]
        );
    }

    #[test]
    fn multi_frame_datagram_round_trip() {
        let frames: Vec<AudioPacket> = (0..4u32)
            .map(|i| {
                AudioPacket::new(
                    AudioCodec::Opus,
                    100 + i,
                    (100 + i as u64) * AudioFormat::SAMPLES_PER_FRAME as u64,
                    vec![i as u8; 3 + i as usize],
                )
            })
            .collect();
        let primary = frames[3].clone().with_flags(AudioPacketFlags::DISCONTINUITY);
        let datagram = AudioDatagram::with_primary(&primary, &[frames[2].clone(), frames[0].clone()], 0);
        let packets = AudioDatagram::decode(&datagram.encoded()).unwrap().packets();
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0], primary);
        let mut copy2 = frames[2].clone();
        copy2.is_redundant = true;
        let mut copy0 = frames[0].clone();
        copy0.is_redundant = true;
        assert_eq!(packets[1], copy2);
        assert_eq!(packets[2], copy0);
        assert_eq!(AudioPacket::decode(&datagram.encoded()).unwrap(), primary);
    }

    #[test]
    fn redundancy_only_datagram() {
        let datagram = AudioDatagram {
            codec: AudioCodec::Pcm16,
            flags: AudioPacketFlags::NONE,
            sequence: 10,
            sample_time: 10 * AudioFormat::SAMPLES_PER_FRAME as u64,
            source: 0,
            primary_count: 1,
            profile: StreamProfile::Lan,
            entries: vec![DatagramEntry::new(3, vec![1, 2])],
        };
        let packets = AudioDatagram::decode(&datagram.encoded()).unwrap().packets();
        assert_eq!(packets.iter().map(|p| p.sequence).collect::<Vec<_>>(), vec![7]);
        assert!(packets[0].is_redundant);
        assert_eq!(packets[0].sample_time, 7 * AudioFormat::SAMPLES_PER_FRAME as u64);
        assert_eq!(AudioPacket::decode(&datagram.encoded()), Err(AudioPacketError::NoPrimaryFrame));
    }

    #[test]
    fn malformed_entries_are_rejected() {
        let good = AudioDatagram::with_primary(&reference_packet(), &[], 0).encoded();
        assert_eq!(
            AudioDatagram::decode(&good[..good.len() - 1]),
            Err(AudioPacketError::MalformedEntries)
        );
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(AudioDatagram::decode(&trailing), Err(AudioPacketError::MalformedEntries));
        let mut none = good.clone();
        none[7] = 0;
        assert_eq!(
            AudioDatagram::decode(&none[..AudioDatagram::HEADER_SIZE]),
            Err(AudioPacketError::MalformedEntries)
        );
        let twice = AudioDatagram {
            codec: AudioCodec::Pcm16,
            flags: AudioPacketFlags::NONE,
            sequence: 5,
            sample_time: 0,
            source: 0,
            primary_count: 1,
            profile: StreamProfile::Lan,
            entries: vec![DatagramEntry::new(1, vec![1]), DatagramEntry::new(1, vec![2])],
        };
        assert_eq!(AudioDatagram::decode(&twice.encoded()), Err(AudioPacketError::MalformedEntries));
    }

    #[test]
    fn reserved_bits_and_bad_slot_codes_are_rejected() {
        let mut bytes = reference_packet().encoded();
        bytes[25] |= 0x08; // bit 11 of the length field
        assert_eq!(AudioDatagram::decode(&bytes), Err(AudioPacketError::MalformedEntries));
        let mut bytes = reference_packet().encoded();
        bytes[25] |= 0x60; // slots code 3
        assert_eq!(AudioDatagram::decode(&bytes), Err(AudioPacketError::MalformedEntries));
    }

    #[test]
    fn sequence_is_after_follows_rfc1982() {
        let cases: [(u32, u32, bool); 9] = [
            (5, 3, true),
            (3, 5, false),
            (7, 7, false),
            (0, u32::MAX, true),
            (1, u32::MAX, true),
            (u32::MAX, 0, false),
            (u32::MAX - 2, 0, false),
            (0, u32::MAX - 2, true),
            (0, u32::MAX - 1, true),
        ];
        for (a, b, expected) in cases {
            assert_eq!(sequence_is_after(a, b), expected, "{a} after {b}");
        }
    }

    #[test]
    fn source_tag_is_fnv1a_lowercased_and_never_zero() {
        assert_eq!(source_tag(""), 0x811C_9DC5);
        assert_eq!(source_tag("ABC"), source_tag("abc"));
    }
}
