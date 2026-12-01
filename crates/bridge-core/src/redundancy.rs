//! Loss recovery by redundancy: `DatagramLayout` and `RedundancyPacker`
//! (port of the second half of Swift `AudioPacket.swift`).

use crate::format::AudioFormat;
use crate::packet::{AudioCodec, AudioDatagram, AudioPacket, AudioPacketFlags, DatagramEntry, StreamProfile};

/// Redundancy constants of the LAN layout.
pub struct AudioRedundancy;

impl AudioRedundancy {
    pub const ENABLED: bool = true;
    /// PCM16: one copy 3 × 5 ms later.
    pub const PCM_OFFSETS: &'static [usize] = &[3];
    /// Opus: every datagram carries the previous four frames.
    pub const OPUS_OFFSETS: &'static [usize] = &[1, 2, 3, 4];
    /// The farthest LAN offset of any codec.
    pub const MAX_OFFSET: usize = 4;

    pub fn offsets(codec: AudioCodec) -> &'static [usize] {
        match codec {
            AudioCodec::Pcm16 => Self::PCM_OFFSETS,
            AudioCodec::Opus => Self::OPUS_OFFSETS,
        }
    }
}

/// How frames are grouped into datagrams and repeated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatagramLayout {
    pub frames_per_datagram: usize,
    pub pcm_offsets: Vec<usize>,
    pub opus_offsets: Vec<usize>,
}

impl DatagramLayout {
    pub fn new(frames_per_datagram: usize, pcm_offsets: &[usize], opus_offsets: &[usize]) -> Self {
        assert!((1..=AudioDatagram::MAX_PRIMARY_COUNT).contains(&frames_per_datagram), "1...8 frames");
        assert!(
            pcm_offsets.iter().chain(opus_offsets).all(|o| (1..=255).contains(o)),
            "offsets in 1...255"
        );
        assert!(opus_offsets.iter().all(|&o| o >= frames_per_datagram), "copies must precede the primaries");
        let mut pcm = pcm_offsets.to_vec();
        pcm.sort_unstable();
        let mut opus = opus_offsets.to_vec();
        opus.sort_unstable();
        Self { frames_per_datagram, pcm_offsets: pcm, opus_offsets: opus }
    }

    /// One frame per datagram, the `AudioRedundancy` copies.
    pub fn lan() -> Self {
        if AudioRedundancy::ENABLED {
            Self::new(1, AudioRedundancy::PCM_OFFSETS, AudioRedundancy::OPUS_OFFSETS)
        } else {
            Self::new(1, &[], &[])
        }
    }

    /// One 20 ms Opus frame per datagram, repeating the previous two frames
    /// (offsets 4 and 8 slots) as low-rate copies.
    pub fn wan() -> Self {
        Self::new(
            1,
            AudioRedundancy::PCM_OFFSETS,
            if AudioRedundancy::ENABLED { &[4, 8] } else { &[] },
        )
    }

    fn offsets(&self, codec: AudioCodec) -> &[usize] {
        match codec {
            AudioCodec::Pcm16 => &self.pcm_offsets,
            AudioCodec::Opus => &self.opus_offsets,
        }
    }

    pub fn max_offset(&self) -> usize {
        self.pcm_offsets.iter().chain(&self.opus_offsets).copied().max().unwrap_or(0)
    }
}

/// Turns a stream of frames into datagrams with redundant copies. Every
/// datagram's entries share its header codec. Not thread-safe; owned by one
/// sender thread.
#[derive(Clone, Debug)]
pub struct RedundancyPacker {
    lan_layout: DatagramLayout,
    wan_layout: DatagramLayout,
    max_datagram_bytes: usize,
    /// Frames already sent as primaries, newest last.
    history: Vec<AudioPacket>,
    /// Opus frames waiting for their group to fill.
    pending: Vec<AudioPacket>,
    /// Stamped into every datagram header.
    pub source_tag: u32,
    /// Profile marked in every datagram; it picks the layout.
    pub profile: StreamProfile,
}

impl Default for RedundancyPacker {
    fn default() -> Self {
        Self::new(DatagramLayout::lan(), DatagramLayout::wan(), AudioFormat::MAX_DATAGRAM_BYTES)
    }
}

impl RedundancyPacker {
    pub fn new(lan: DatagramLayout, wan: DatagramLayout, max_datagram_bytes: usize) -> Self {
        let depth = lan.max_offset().max(wan.max_offset());
        Self {
            lan_layout: lan,
            wan_layout: wan,
            max_datagram_bytes,
            history: Vec::with_capacity(depth + 1),
            pending: Vec::with_capacity(AudioDatagram::MAX_PRIMARY_COUNT),
            source_tag: 0,
            profile: StreamProfile::Lan,
        }
    }

    /// A single-frame packer repeating frames of every codec at `offsets`.
    pub fn with_offsets(offsets: &[usize], max_datagram_bytes: usize) -> Self {
        let layout = DatagramLayout::new(1, offsets, offsets);
        Self::new(layout.clone(), layout, max_datagram_bytes)
    }

    fn history_depth(&self) -> usize {
        self.lan_layout.max_offset().max(self.wan_layout.max_offset())
    }

    fn layout(&self) -> &DatagramLayout {
        if self.profile == StreamProfile::Wan {
            &self.wan_layout
        } else {
            &self.lan_layout
        }
    }

    /// A multi-slot (20 ms) frame always takes the WAN copy offsets.
    fn layout_for(&self, frame: &AudioPacket) -> DatagramLayout {
        if frame.frame_slots > 1 {
            self.wan_layout.clone()
        } else {
            self.layout().clone()
        }
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.pending.clear();
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Switches the profile; returns the held frames' datagram (sent under
    /// the old profile) if any.
    pub fn set_profile(&mut self, profile: StreamProfile) -> Vec<Vec<u8>> {
        if profile == self.profile {
            return Vec::new();
        }
        let out = self.flush();
        self.profile = profile;
        out
    }

    /// Sends the held frames now (an incomplete group).
    pub fn flush(&mut self) -> Vec<Vec<u8>> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let group = std::mem::take(&mut self.pending);
        let layout = self.layout().clone();
        self.emit(&group, &layout)
    }

    /// The datagrams to send for `frame`, in send order.
    pub fn pack(&mut self, frame: AudioPacket) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let layout = self.layout_for(&frame);
        let grouped =
            layout.frames_per_datagram > 1 && frame.codec == AudioCodec::Opus && frame.frame_slots == 1;
        let discontinuity = frame.flags.contains(AudioPacketFlags::DISCONTINUITY);
        if !self.pending.is_empty()
            && (!grouped || frame.codec != self.pending[0].codec || discontinuity)
        {
            out.extend(self.flush());
        }
        if discontinuity {
            self.history.clear();
        }
        if grouped {
            self.pending.push(frame);
            if self.pending.len() >= layout.frames_per_datagram {
                out.extend(self.flush());
            }
        } else {
            out.extend(self.emit(std::slice::from_ref(&frame), &layout));
        }
        out
    }

    fn emit(&mut self, primaries: &[AudioPacket], layout: &DatagramLayout) -> Vec<Vec<u8>> {
        let reference = &primaries[primaries.len() - 1];
        let primary_count = primaries.len();
        let mut redundant: Vec<AudioPacket> = Vec::new();
        for candidate in self.history.iter().rev() {
            let distance = reference.sequence.wrapping_sub(candidate.sequence);
            if distance <= u8::MAX as u32
                && distance as usize >= primary_count
                && layout.offsets(candidate.codec).contains(&(distance as usize))
            {
                redundant.push(candidate.clone());
            }
        }

        let mut datagrams = Vec::new();
        let mut current = AudioDatagram::with_primaries(primaries, &[], self.source_tag, self.profile);
        let mut size = AudioDatagram::encoded_size(primaries.iter().map(|p| p.payload.len()));
        for copy in &redundant {
            let entry = DatagramEntry::copy(copy, reference.sequence);
            let added = AudioDatagram::ENTRY_HEADER_SIZE + entry.payload.len();
            if (copy.codec != current.codec || size + added > self.max_datagram_bytes)
                && !current.entries.is_empty()
            {
                datagrams.push(current.encoded());
                current = AudioDatagram {
                    codec: copy.codec,
                    flags: AudioPacketFlags::NONE,
                    sequence: reference.sequence,
                    sample_time: reference.sample_time,
                    source: self.source_tag,
                    primary_count,
                    profile: self.profile,
                    entries: Vec::new(),
                };
                size = AudioDatagram::HEADER_SIZE;
            }
            current.entries.push(entry);
            size += added;
        }
        datagrams.push(current.encoded());

        let depth = self.history_depth();
        if depth > 0 {
            self.history.extend(primaries.iter().cloned());
            if self.history.len() > depth {
                let excess = self.history.len() - depth;
                self.history.drain(..excess);
            }
        }
        datagrams
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opus(seq: u32) -> AudioPacket {
        AudioPacket::new(
            AudioCodec::Opus,
            seq,
            seq as u64 * AudioFormat::SAMPLES_PER_FRAME as u64,
            vec![seq as u8; 120],
        )
    }

    #[test]
    fn lan_opus_datagram_carries_previous_four_frames() {
        let mut packer = RedundancyPacker::default();
        let mut last = Vec::new();
        for seq in 0..6 {
            last = packer.pack(opus(seq));
            assert_eq!(last.len(), 1);
        }
        let datagram = AudioDatagram::decode(&last[0]).unwrap();
        let offsets: Vec<u8> = datagram.entries.iter().map(|e| e.offset).collect();
        assert_eq!(offsets, vec![0, 1, 2, 3, 4]);
        // 24 + 5 × (3 + 120) = 639 B, the size documented in Swift.
        assert_eq!(last[0].len(), 639);
    }

    #[test]
    fn pcm_copy_goes_in_its_own_datagram() {
        let mut packer = RedundancyPacker::default();
        let pcm = |seq: u32| AudioPacket::new(AudioCodec::Pcm16, seq, 0, vec![0; 960]);
        for seq in 0..3 {
            assert_eq!(packer.pack(pcm(seq)).len(), 1);
        }
        let out = packer.pack(pcm(3));
        assert_eq!(out.len(), 2);
        let copy = AudioDatagram::decode(&out[1]).unwrap();
        assert!(!copy.has_primary());
        assert_eq!(copy.entries[0].offset, 3);
    }

    #[test]
    fn discontinuity_clears_history() {
        let mut packer = RedundancyPacker::default();
        for seq in 0..4 {
            packer.pack(opus(seq));
        }
        let out = packer.pack(opus(4).with_flags(AudioPacketFlags::DISCONTINUITY));
        assert_eq!(AudioDatagram::decode(&out[0]).unwrap().entries.len(), 1);
    }
}
