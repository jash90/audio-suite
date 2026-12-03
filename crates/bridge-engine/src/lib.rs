//! Receiver and sender pipelines of the suite: the threads, sockets and
//! timers around the pure logic in `bridge-core` and `bridge-proto`.
//!
//! - [`udp_receiver`]: the audio socket, datagram ingest into the jitter
//!   buffer, and receiver keepalives.
//! - [`voice_socket`]: the voice service class (DSCP EF, Apple's
//!   `NET_SERVICE_TYPE_VO`) of the sender's and receiver's audio sockets.
//! - [`control_client`]: the TCP control connection to a Mac.
//! - [`jsonl`], [`stats`]: bounded JSON-lines logs and the stats line.
//! - [`pipeline`]: the playout renderer (reader → resampler → device, in the
//!   device callback), the sink supervisor (watchdog, device errors,
//!   default-output changes) and the playout thread around it.
//! - [`opus_playout`]: libopus as the playout reader's decoder.
//!
//! The desktop sender (M3.1):
//! - [`sender_service`]: the sender's threads around the pieces below.
//! - [`sender_core`], [`sender_frames`], [`stream_encoder`]: source →
//!   resampler → 5 ms frames → encoder → packer, and the clock for a
//!   starved source.
//! - [`sender_control`], [`control_server`]: the control state machine and
//!   the TCP control listener phones connect to.
//! - [`udp_sender`], [`receiver_endpoint`]: the audio socket with keepalive
//!   liveness, and which receiver address it sends to.
//! - [`thread_qos`]: thread priority for the pipeline and control threads.
//! - [`sender_output`], [`output_restore`]: the Mac's virtual output
//!   "iPhone (Mac Audio Bridge)": its volume keys as the gain, and
//!   streaming that follows the default output (the Swift sender's
//!   automatic mode).
//! - [`now_playing`]: media control of the sender's computer from the phone
//!   (Now Playing out, `media` commands in).
//! - [`sender_mic`], [`mic_engine`]: "Talk through iPhone": the phone's
//!   microphone played into the driver's mic device.

pub mod control_client;
pub mod control_server;
pub mod jsonl;
pub mod mic_engine;
#[cfg(target_os = "macos")]
pub mod mic_macos;
pub mod now_playing;
#[cfg(target_os = "macos")]
pub mod now_playing_macos;
pub mod opus_playout;
pub mod output_restore;
pub mod pipeline;
pub mod receiver_endpoint;
pub mod receiver_path;
pub mod sender_control;
pub mod sender_core;
pub mod sender_frames;
pub mod sender_internet;
pub mod sender_output;
#[cfg(target_os = "macos")]
pub mod sender_output_macos;
pub mod sender_mic;
pub mod sender_service;
pub mod sender_takeover;
pub mod stats;
pub mod stream_encoder;
pub mod tailscale_monitor;
pub mod thread_qos;
pub mod udp_receiver;
pub mod udp_sender;
pub mod voice_socket;

pub use control_client::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, ReconnectPolicy, SendError,
};
pub use jsonl::RollingJsonlWriter;
pub use opus_playout::OpusPlayoutDecoder;
pub use pipeline::{
    jitter_source, try_jitter_source, DecoderFactory, DefaultDeviceProbe, PlayoutLatency, PlayoutOptions,
    PlayoutRenderer, PlayoutShared, PlayoutStatus, ReceiverPlayout, RestartReason, SinkSupervisor, SourceFactory,
    SupervisorConfig,
};
pub use stats::{unix_timestamp, StatsLine, StatsSampler};
pub use udp_receiver::{UdpReceiver, UdpReceiverConfig, UdpReceiverCounters};
