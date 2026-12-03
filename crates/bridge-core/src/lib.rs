//! Platform-independent core of the audio bridge.
//!
//! A port of the Swift `BridgeCore` package
//! (`apple/mac-audio-bridge/Packages/BridgeCore`), wire-compatible with it:
//! datagrams encoded here are byte-identical to the Swift sender's, and the
//! Swift receiver decodes them (see `tests/swift_compat.rs` and
//! `docs/protocol.md`).
//!
//! `playout` (the receiver's playout reader with concealment), `resampler`
//! and `watchdog` are ports of `PCMFrameReader.swift`, `LinearResampler.swift`
//! and `PlaybackWatchdog.swift`; `sim` (feature `test-support`) holds the
//! network scenarios and the crackle metric for playout tests.
//!
//! No I/O, no clocks, no platform APIs: callers inject time and own the
//! threads. Everything here builds for macOS, iOS, Android, Linux and Windows.

pub mod delay_histogram;
pub mod format;
pub mod jitter_buffer;
pub mod packet;
pub mod playout;
pub mod realtime;
pub mod redundancy;
pub mod resampler;
#[cfg(feature = "test-support")]
pub mod sim;
pub mod spsc;
pub mod watchdog;

pub use delay_histogram::{DelayHistogram, DelayPercentiles};
pub use format::AudioFormat;
pub use jitter_buffer::{
    CatchUp, JitterBuffer, JitterBufferConfig, JitterBufferOutput, JitterBufferStats, JitterLatencyMode,
    PlayoutFrame, PlayoutSlot, TargetEstimator,
};
pub use packet::{
    sequence_is_after, source_tag, AudioCodec, AudioDatagram, AudioPacket, AudioPacketError, AudioPacketFlags,
    DatagramEntry, StreamProfile,
};
pub use playout::{ConcealmentStats, PcmFrameReader, PlayoutDecoder, PlayoutReaderShared, PlayoutStream};
pub use redundancy::{AudioRedundancy, DatagramLayout, RedundancyPacker};
pub use resampler::LinearResampler;
pub use spsc::{spsc_ring, SpscConsumer, SpscProducer};
pub use watchdog::{PlaybackWatchdog, PlaybackWatchdogConfig, StallReason, WatchdogVerdict};
