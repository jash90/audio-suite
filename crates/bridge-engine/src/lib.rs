//! Receiver and sender pipelines of the suite: the threads, sockets and
//! timers around the pure logic in `bridge-core` and `bridge-proto`.
//!
//! - [`udp_receiver`]: the audio socket, datagram ingest into the jitter
//!   buffer, and receiver keepalives.
//! - [`control_client`]: the TCP control connection to a Mac.
//! - [`jsonl`], [`stats`]: bounded JSON-lines logs and the stats line.
//! - [`pipeline`]: the playout pump (reader → resampler → ring), the sink
//!   supervisor (watchdog, device errors, default-output changes) and the
//!   playout thread around both.
//! - [`opus_playout`]: libopus as the playout reader's decoder.

pub mod control_client;
pub mod jsonl;
pub mod opus_playout;
pub mod pipeline;
pub mod stats;
pub mod udp_receiver;

pub use control_client::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, ReconnectPolicy, SendError,
};
pub use jsonl::RollingJsonlWriter;
pub use opus_playout::OpusPlayoutDecoder;
pub use pipeline::{
    DefaultDeviceProbe, PlayoutOptions, PlayoutPump, PlayoutStatus, PumpConfig, PumpShared, ReceiverPlayout,
    RestartReason, SinkSupervisor, SupervisorConfig,
};
pub use stats::{unix_timestamp, StatsLine, StatsSampler};
pub use udp_receiver::{UdpReceiver, UdpReceiverConfig, UdpReceiverCounters};
