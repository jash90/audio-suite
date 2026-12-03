//! UniFFI facade of the receiver engine for the iOS and Android apps.
//!
//! - [`Receiver`]: a receiver session (UDP ingest, jitter buffer, optional
//!   control connection to one Mac, playout watchdog, events to a
//!   [`ReceiverListener`] the app implements).
//! - [`Renderer`]: the playout the app's audio callback pulls through the C
//!   function [`render::suite_ffi_render`] (`include/suite_ffi_render.h`),
//!   because a UniFFI call cannot pass a buffer pointer without allocating.
//! - Plain values in [`types`].
//!
//! The app keeps the audio session and device (Swift `AVAudioSession` /
//! `AVAudioEngine`) and the service discovery (`NWBrowser`, `NsdManager`);
//! see `docs/reports/m4-1-report.md`.

uniffi::setup_scaffolding!();

pub mod events;
pub mod receiver;
pub mod render;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod types;

pub use events::{ReceiverEvent, ReceiverListener};
pub use receiver::{Receiver, ReceiverStats};
pub use render::{suite_ffi_render, Renderer, CHUNK_FRAMES};
pub use types::{
    default_receiver_config, engine_version, receiver_service_name, Codec, GateMode, InternetQuality, LatencyMode, MediaCommand,
    NetworkKind, ReceiverConfig, ReceiverError, SourceInfo, SourceTarget, StallKind, StreamPath, StreamProfile,
    StreamQuality,
};
