//! Platform-independent core of the audio bridge.
//!
//! A port of the Swift `BridgeCore` package (mac-audio-bridge,
//! `Packages/BridgeCore`), wire-compatible with it: datagrams encoded here are
//! byte-identical to the Swift sender's, and the Swift receiver decodes them
//! (see `tests/swift_compat.rs` and `docs/protocol.md`).
//!
//! No I/O, no clocks, no platform APIs: callers inject time and own the
//! threads. Everything here builds for macOS, iOS, Android, Linux and Windows.

pub mod delay_histogram;
pub mod format;
pub mod jitter_buffer;
pub mod packet;
pub mod redundancy;
pub mod spsc;

pub use delay_histogram::{DelayHistogram, DelayPercentiles};
pub use format::AudioFormat;
pub use jitter_buffer::{
    JitterBuffer, JitterBufferConfig, JitterBufferOutput, JitterBufferStats, JitterLatencyMode,
    PlayoutFrame, PlayoutSlot, TargetEstimator,
};
pub use packet::{
    sequence_is_after, source_tag, AudioCodec, AudioDatagram, AudioPacket, AudioPacketError, AudioPacketFlags,
    DatagramEntry, StreamProfile,
};
pub use redundancy::{AudioRedundancy, DatagramLayout, RedundancyPacker};
pub use spsc::{spsc_ring, SpscConsumer, SpscProducer};
