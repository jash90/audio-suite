//! Loopback tests of the control client against a fake Mac control server.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, ReconnectPolicy, SendError,
};
use bridge_proto::control::{ControlMessage, SourceStatus};
use bridge_proto::framing::encode_frame;
use bridge_proto::media::MediaCommand;
use bridge_proto::quality::{InternetQuality, StreamQuality};

const TIMEOUT: Duration = Duration::from_secs(3);

/// The hello iOS would send for this receiver, byte for byte (sorted keys,
/// version-1 envelope, empty tailnet list left out).
const HELLO_JSON: &str = concat!(
    r#"{"hello":{"expensivePath":false,"network":"wired","phoneID":"rid-1","#,
    r#""phoneName":"Desk PC 7KQ2","protocolVersion":6,"receiverService":"Desk PC 7KQ2"},"type":"hello","v":1}"#
);

fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

fn start_client(address: SocketAddr) -> (ControlClient, Receiver<ControlEvent>) {
    let mut config = ControlClientConfig::new(
        ControlTarget::Address(address),
        receiver_hello("rid-1", "Desk PC 7KQ2", "wired", false, vec![]),
    );
    config.reconnect = ReconnectPolicy {
        initial: Duration::from_millis(50),
        factor: 2.0,
        max: Duration::from_millis(200),
        after_incompatible: Duration::from_millis(50),
    };
    ControlClient::start(config).unwrap()
}

fn accept(listener: &TcpListener) -> TcpStream {
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream
}

fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).unwrap();
    let mut payload = vec![0u8; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut payload).unwrap();
    payload
}

fn next_event(events: &Receiver<ControlEvent>) -> ControlEvent {
    events.recv_timeout(TIMEOUT).expect("no control event")
}

fn status(protocol_version: i64) -> SourceStatus {
    SourceStatus {
        source_id: "mac-1".into(),
        name: "Studio Mac".into(),
        source_tag: 42,
        streaming_to_you: true,
        volume: 0.7,
        quality: StreamQuality::Opus128,
        internet_quality: Some(InternetQuality::Saver),
        protocol_version: Some(protocol_version),
        ..Default::default()
    }
}

#[test]
fn hello_arrives_byte_exact_and_status_is_parsed() {
    let (listener, address) = listener();
    let (client, events) = start_client(address);
    let mut server = accept(&listener);

    assert_eq!(String::from_utf8(read_frame(&mut server)).unwrap(), HELLO_JSON);
    assert!(matches!(next_event(&events), ControlEvent::Connected { peer, .. } if peer == address));

    let sent = status(5);
    server.write_all(&ControlMessage::Status(sent.clone()).frame()).unwrap();
    assert_eq!(next_event(&events), ControlEvent::Message(ControlMessage::Status(sent)));
    assert_eq!(client.peer_protocol_version(), Some(5));

    // Commands arrive as the Mac expects them.
    client.connect().unwrap();
    client.set_volume(0.5).unwrap();
    client.set_quality(StreamQuality::Pcm).unwrap();
    client.set_internet_quality(InternetQuality::High).unwrap();
    client.media(MediaCommand::NextTrack).unwrap();
    client.disconnect().unwrap();
    let received: Vec<ControlMessage> =
        (0..6).map(|_| ControlMessage::decode(&read_frame(&mut server)).unwrap()).collect();
    assert_eq!(
        received,
        [
            ControlMessage::Connect,
            ControlMessage::SetVolume(0.5),
            ControlMessage::SetQuality(StreamQuality::Pcm),
            ControlMessage::SetInternetQuality(InternetQuality::High),
            ControlMessage::Media(MediaCommand::NextTrack),
            ControlMessage::Disconnect,
        ]
    );
    client.stop();
}

#[test]
fn gated_messages_wait_for_a_status_with_the_version() {
    let (listener, address) = listener();
    let (client, events) = start_client(address);
    let mut server = accept(&listener);
    read_frame(&mut server);
    next_event(&events);

    assert_eq!(
        client.media(MediaCommand::Play),
        Err(SendError::UnsupportedByPeer { required: 2, peer: None })
    );
    server.write_all(&ControlMessage::Status(status(2)).frame()).unwrap();
    next_event(&events);
    client.media(MediaCommand::Play).unwrap();
    assert_eq!(
        client.set_internet_quality(InternetQuality::Floor),
        Err(SendError::UnsupportedByPeer { required: 5, peer: Some(2) })
    );
    assert_eq!(ControlMessage::decode(&read_frame(&mut server)).unwrap(), ControlMessage::Media(MediaCommand::Play));
}

#[test]
fn reconnects_and_says_hello_again_after_the_server_drops() {
    let (listener, address) = listener();
    let (client, events) = start_client(address);
    let mut first = accept(&listener);
    read_frame(&mut first);
    assert!(matches!(next_event(&events), ControlEvent::Connected { .. }));
    drop(first);
    assert_eq!(next_event(&events), ControlEvent::Disconnected);
    assert_eq!(client.set_volume(0.1), Err(SendError::NotConnected));

    let mut second = accept(&listener);
    assert_eq!(String::from_utf8(read_frame(&mut second)).unwrap(), HELLO_JSON);
    assert!(matches!(next_event(&events), ControlEvent::Connected { .. }));
    assert!(client.is_connected());
}

#[test]
fn keeps_retrying_while_nothing_listens() {
    // Reserve a port, then close it so connects are refused.
    let (listener, address) = listener();
    drop(listener);
    let (_client, events) = start_client(address);
    assert_eq!(next_event(&events), ControlEvent::Disconnected);
    assert_eq!(next_event(&events), ControlEvent::Disconnected);
    // The port can be bound again: the client connects on its next try.
    let Ok(listener) = TcpListener::bind(address) else { return };
    let mut server = accept(&listener);
    read_frame(&mut server);
    while let Ok(event) = events.recv_timeout(TIMEOUT) {
        if matches!(event, ControlEvent::Connected { .. }) {
            return;
        }
    }
    panic!("never connected");
}

#[test]
fn a_version_mismatch_is_reported_and_closes() {
    let (listener, address) = listener();
    let (_client, events) = start_client(address);
    let mut server = accept(&listener);
    read_frame(&mut server);
    next_event(&events);
    // A malformed frame is skipped, then the mismatch is fatal.
    server.write_all(&encode_frame(b"not json")).unwrap();
    server.write_all(&encode_frame(br#"{"type":"status","v":9}"#)).unwrap();
    assert_eq!(next_event(&events), ControlEvent::Incompatible(9));
    assert_eq!(next_event(&events), ControlEvent::Disconnected);
}

#[test]
fn a_silent_mac_is_dropped_as_stale() {
    let (listener, address) = listener();
    let mut config = ControlClientConfig::new(
        ControlTarget::Address(address),
        receiver_hello("rid-1", "Desk PC 7KQ2", "wired", false, vec![]),
    );
    config.stale_after = Duration::from_millis(300);
    let (_client, events) = ControlClient::start(config).unwrap();
    let mut server = accept(&listener);
    read_frame(&mut server);
    next_event(&events);
    assert_eq!(next_event(&events), ControlEvent::Disconnected);
}
