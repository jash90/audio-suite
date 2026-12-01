//! Receiver and sender pipelines of the suite: the threads, sockets and
//! timers around the pure logic in `bridge-core` and `bridge-proto`.
//!
//! - [`udp_receiver`]: the audio socket, datagram ingest into the jitter
//!   buffer, and receiver keepalives.
//! - [`control_client`]: the TCP control connection to a Mac.
//! - [`jsonl`], [`stats`]: bounded JSON-lines logs and the stats line.
//! - [`pipeline`]: the playout renderer (reader → resampler → device, in the
//!   device callback), the sink supervisor (watchdog, device errors,
//!   default-output changes) and the playout thread around it.
//! - [`opus_playout`]: libopus as the playout reader's decoder.

pub mod control_client;
pub mod control_server;
pub mod jsonl;
pub mod opus_playout;
pub mod pipeline;
pub mod receiver_endpoint;
pub mod sender_control;
pub mod sender_core;
pub mod sender_frames;
pub mod sender_service;
pub mod stats;
pub mod stream_encoder;
pub mod thread_qos;
pub mod udp_receiver;
pub mod udp_sender;

pub use control_client::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, ReconnectPolicy, SendError,
};
pub use jsonl::RollingJsonlWriter;
pub use opus_playout::OpusPlayoutDecoder;
pub use pipeline::{
    jitter_source, DecoderFactory, DefaultDeviceProbe, PlayoutLatency, PlayoutOptions, PlayoutRenderer, PlayoutShared,
    PlayoutStatus, ReceiverPlayout, RestartReason, SinkSupervisor, SourceFactory, SupervisorConfig,
};
pub use stats::{unix_timestamp, StatsLine, StatsSampler};
pub use udp_receiver::{UdpReceiver, UdpReceiverConfig, UdpReceiverCounters};
