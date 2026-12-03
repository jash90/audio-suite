//! Events from the session to the app, through a listener the app
//! implements (a Swift class or a Kotlin object).
//!
//! The listener is called on the session's own event thread, never on the
//! audio thread and never while the session holds a lock that a
//! [`crate::Receiver`] method takes, so the app may call back into the
//! receiver (even [`crate::Receiver::stop`]) from `on_event`. The app hops to
//! its UI thread itself.

use bridge_engine::ControlEvent;
use bridge_proto::control::ControlMessage;

use crate::types::{Codec, NetworkKind, SourceInfo, StallKind};

/// Implemented by the app.
#[uniffi::export(with_foreign)]
pub trait ReceiverListener: Send + Sync {
    fn on_event(&self, event: ReceiverEvent);
}

/// A state change of the session.
// A few events per second, each lowered into a buffer by UniFFI anyway; boxing
// the status would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(uniffi::Enum, Clone, Debug, PartialEq)]
pub enum ReceiverEvent {
    /// The control connection is up; the hello was sent.
    ControlConnected { peer: String, network: NetworkKind },
    /// The control connection dropped; the client reconnects on its own.
    ControlDisconnected,
    /// The Mac sent its status (also after every change on the Mac).
    SourceStatus { status: SourceInfo },
    /// The Mac's user selected this receiver.
    Claimed,
    /// The Mac speaks an incompatible control version.
    Incompatible { peer_version: i64 },
    /// The resolved address is not on the LAN, the tailnet or loopback.
    Refused { peer: String },
    /// Audio now comes from another address (`None`: none adopted).
    SenderChanged { address: Option<String> },
    /// The gate, open (`GateMode::AdoptAny`), adopted the stream with this
    /// source tag by itself; the app's arbiter decides what it means (Swift
    /// `UDPReceiver.onSourceAdopted`).
    SourceAdopted { tag: u32 },
    /// The UDP socket died (iOS can reclaim a suspended app's sockets) and
    /// the session bound a new one, on this port: the same one when it was
    /// free. Advertise it again (the old `NWListener` was recreated the
    /// same way).
    SocketRebound { port: u16 },
    /// The playout reader started playing another codec or frame size
    /// (also the first frame of a stream).
    CodecChanged { codec: Codec, frame_ms: u32, payload_bytes: u32 },
    /// Packets arrive but nothing plays: restart the audio engine (call
    /// [`crate::Renderer::restart`] before starting it again).
    AudioStalled { reason: StallKind },
    /// A failure the app may want to show (control client start, ...).
    Error { message: String },
}

/// What a control event means for the app; `None` for messages the
/// facade does not surface (mic and Now Playing, see the M4.1 report).
pub(crate) fn translate(event: &ControlEvent) -> Option<ReceiverEvent> {
    Some(match event {
        ControlEvent::Connected { peer, kind } => {
            ReceiverEvent::ControlConnected { peer: peer.to_string(), network: (*kind).into() }
        }
        ControlEvent::Disconnected => ReceiverEvent::ControlDisconnected,
        ControlEvent::Message(ControlMessage::Status(status)) => {
            ReceiverEvent::SourceStatus { status: SourceInfo::from(status) }
        }
        ControlEvent::Message(ControlMessage::Claim) => ReceiverEvent::Claimed,
        ControlEvent::Message(_) => return None,
        ControlEvent::Incompatible(version) => ReceiverEvent::Incompatible { peer_version: *version },
        ControlEvent::Refused(peer) => ReceiverEvent::Refused { peer: peer.to_string() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_proto::control::SourceStatus;
    use bridge_proto::trust::NetworkAddressKind;

    #[test]
    fn control_events_translate() {
        let peer = "192.168.1.20:49001".parse().unwrap();
        assert_eq!(
            translate(&ControlEvent::Connected { peer, kind: NetworkAddressKind::Lan }),
            Some(ReceiverEvent::ControlConnected { peer: "192.168.1.20:49001".into(), network: NetworkKind::Lan })
        );
        let status = SourceStatus {
            name: "Studio".into(),
            streaming_to_you: true,
            volume: 0.5,
            path: Some(bridge_proto::quality::StreamPath::TailscaleRelay),
            tailnet_addresses: Some(vec!["100.64.0.2".into()]),
            ..Default::default()
        };
        let Some(ReceiverEvent::SourceStatus { status: info }) =
            translate(&ControlEvent::Message(ControlMessage::Status(status)))
        else {
            panic!()
        };
        assert_eq!((info.name.as_str(), info.streaming_to_you, info.volume), ("Studio", true, 0.5));
        assert_eq!(info.path, Some(crate::types::StreamPath::TailscaleRelay));
        assert_eq!(info.tailnet_addresses, vec!["100.64.0.2".to_owned()]);
        assert_eq!(translate(&ControlEvent::Message(ControlMessage::Claim)), Some(ReceiverEvent::Claimed));
        assert_eq!(translate(&ControlEvent::Message(ControlMessage::MicStart)), None);
        assert_eq!(translate(&ControlEvent::Incompatible(9)), Some(ReceiverEvent::Incompatible { peer_version: 9 }));
    }
}
