//! Protocol layer of the audio bridge, ported 1:1 from the Swift
//! `BridgeCore` package (`apple/mac-audio-bridge/Packages/BridgeCore` in this
//! repository; ported at standalone mac-audio-bridge 03b8216, `3bf1f52` here).
//!
//! - `keepalive`: the receiver's 16-byte "MABK" liveness datagram.
//! - `mic`: the phone → Mac mic datagram (version 5), mic packer, demand, resampler and frame reader.
//! - `quality`: LAN / Internet quality ladders, stream encoding and path.
//! - `control`, `media`: control-protocol envelopes (version 5) and the
//!   now-playing / media-command types they carry.
//! - `framing`: the length-prefixed control frame decoder.
//! - `trust`: address classification and the control trust rule.
//! - `tailscale`: parsing of `tailscale status --json` (peer paths).
//! - `selection`, `arbiter`, `failover`: receiver selection, source
//!   arbitration and path failover.
//!
//! Like `bridge-core`, nothing here does I/O, reads a clock or spawns a
//! thread: time is passed in by the caller.

pub mod arbiter;
pub mod control;
pub mod failover;
pub mod framing;
pub mod keepalive;
pub mod media;
pub mod mic;
pub mod quality;
pub mod selection;
pub mod tailscale;
pub mod trust;
