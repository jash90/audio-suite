//! The blocking I/O shell of `peer-link` (feature `net`): byte transports
//! (TCP, and an in-memory pair for tests), an authenticated [`link::Link`]
//! over one transport, the [`runner::Runner`] that drives a
//! [`HandoffManager`](crate::handoff::HandoffManager) with real device
//! calls on worker threads, the one-shot [`flows`] of the `suite peer`
//! CLI, the long-lived [`node::Node`] of the tray app (listener, pairing
//! window, one reconnecting session per paired peer), and the phone's
//! [`client::Client`]: the other end of a session, kept up the same way.
//!
//! Unlike the core, this module reads the monotonic clock and spawns
//! threads. Devices, keys and randomness are still injected.

use std::sync::Arc;

use crate::Entropy;

pub mod claims;
pub mod client;
pub mod flows;
pub mod link;
pub mod node;
pub mod runner;
pub mod transport;

pub use claims::{DeviceClaims, HeldOff, HoldOffs};
pub use client::{Client, ClientConfig, ClientError, ClientEvent, ClientListener, ClientSnapshot, ConnectionState, Request};
pub use flows::Shared;
pub use link::Link;
pub use node::{Node, NodeConfig, NodeSnapshot};
pub use runner::{Finished, Plan, Runner, RunnerEvent};
pub use transport::{memory_pair, MemoryTransport, Transport};

/// An owned entropy source that can move to another thread.
pub type BoxedEntropy = Box<dyn Entropy + Send>;
/// Makes a fresh entropy source per connection.
pub type EntropyFactory = Arc<dyn Fn() -> BoxedEntropy + Send + Sync>;
