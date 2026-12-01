//! Receiver and sender pipelines of the suite: the threads, sockets and
//! timers around the pure logic in `bridge-core` and `bridge-proto`.
//!
//! - [`udp_receiver`]: the audio socket, datagram ingest into the jitter
//!   buffer, and receiver keepalives.
//! - [`control_client`]: the TCP control connection to a Mac.
//! - [`jsonl`], [`stats`]: bounded JSON-lines logs and the stats line.

pub mod control_client;
pub mod jsonl;
pub mod stats;
pub mod udp_receiver;

pub use control_client::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, ReconnectPolicy, SendError,
};
pub use jsonl::RollingJsonlWriter;
pub use stats::{unix_timestamp, StatsLine, StatsSampler};
pub use udp_receiver::{UdpReceiver, UdpReceiverConfig, UdpReceiverCounters};
