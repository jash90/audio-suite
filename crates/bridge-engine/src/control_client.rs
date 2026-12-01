//! Control connection to one Mac (Swift `ControlClient` plus the reconnect
//! loop of `SourcesModel`).
//!
//! TCP to the Mac's `_macaudiosrc._tcp` instance or to an address on the
//! control port. On every connection the client sends `hello` first, then
//! delivers decoded messages as [`ControlEvent`]s on a channel. A peer
//! outside the LAN, the tailnet and loopback is refused
//! (`NetworkAddress::is_trusted_for_control`). After a disconnect the client
//! reconnects by itself with a backoff ([`ReconnectPolicy`]).
//!
//! The client never sends `connect` / `disconnect` on its own: those are user
//! decisions (iOS sends them as `SourceArbiter` effects), so they are methods
//! the owner calls.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_proto::control::{ControlMessage, ControlProtocol, ControlProtocolError, PhoneHello};
use bridge_proto::framing::ControlFrameDecoder;
use bridge_proto::media::MediaCommand;
use bridge_proto::quality::{InternetQuality, StreamQuality};
use bridge_proto::trust::{NetworkAddress, NetworkAddressKind};
use discovery::ServiceInstance;
use socket2::{SockRef, TcpKeepalive};

/// How often the reader looks at the stop flag and the stale timer.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Where to connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlTarget {
    /// A resolved `_macaudiosrc._tcp` instance.
    Service(ServiceInstance),
    /// A fixed address.
    Address(SocketAddr),
    /// A host name or IP literal (brackets allowed) and a port, resolved on
    /// every attempt.
    Host { host: String, port: u16 },
}

impl ControlTarget {
    /// A typed host on the Mac's fixed control port (Swift `endpoint(host:)`).
    pub fn host(host: impl Into<String>) -> Self {
        ControlTarget::Host { host: host.into(), port: ControlProtocol::PREFERRED_PORT }
    }

    /// Addresses to try, in order. IPv4 first, then routable IPv6, then
    /// IPv6 link-local last (a `ServiceInstance` carries no scope id, so a
    /// link-local address usually cannot be connected).
    fn candidates(&self) -> Vec<SocketAddr> {
        let mut addresses: Vec<SocketAddr> = match self {
            ControlTarget::Address(address) => vec![*address],
            ControlTarget::Host { host, port } => {
                let trimmed = host.trim_matches(|c| c == '[' || c == ']' || c == ' ');
                (trimmed, *port).to_socket_addrs().map(Iterator::collect).unwrap_or_default()
            }
            ControlTarget::Service(instance) => {
                if instance.addresses.is_empty() {
                    let host = instance.host_name.trim_end_matches('.');
                    (host, instance.port).to_socket_addrs().map(Iterator::collect).unwrap_or_default()
                } else {
                    instance.addresses.iter().map(|ip| SocketAddr::new(*ip, instance.port)).collect()
                }
            }
        };
        addresses.sort_by_key(|address| match address.ip() {
            IpAddr::V4(_) => 0,
            IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => 2,
            IpAddr::V6(_) => 1,
        });
        addresses
    }
}

/// Reconnect delays. Swift uses fixed delays (`SourcesModel.scheduleRetry`:
/// 2 s on the LAN, 10 s for a remote address, 30 s after a version
/// mismatch); here the delay starts at the LAN value and doubles up to
/// `max` while attempts keep failing, and returns to `initial` once a
/// connection was made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReconnectPolicy {
    pub initial: Duration,
    pub factor: f64,
    pub max: Duration,
    /// After the Mac reported another protocol version.
    pub after_incompatible: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(2),
            factor: 2.0,
            max: Duration::from_secs(30),
            after_incompatible: Duration::from_secs(30),
        }
    }
}

impl ReconnectPolicy {
    fn next(&self, delay: Duration) -> Duration {
        delay.mul_f64(self.factor.max(1.0)).min(self.max)
    }
}

/// Settings of [`ControlClient::start`].
#[derive(Clone, Debug)]
pub struct ControlClientConfig {
    pub target: ControlTarget,
    /// Sent first on every connection.
    pub hello: PhoneHello,
    pub reconnect: ReconnectPolicy,
    /// TCP connect timeout per address (Swift: 5 s).
    pub connect_timeout: Duration,
    /// No message for this long closes the connection (the Mac sends a
    /// status at least every 2 s; Swift `staleAfter` = 6 s).
    pub stale_after: Duration,
}

impl ControlClientConfig {
    pub fn new(target: ControlTarget, hello: PhoneHello) -> Self {
        Self {
            target,
            hello,
            reconnect: ReconnectPolicy::default(),
            connect_timeout: Duration::from_secs(5),
            stale_after: Duration::from_secs(6),
        }
    }
}

/// The hello iOS sends (`SourcesModel.hello()`): the receiver's advertised
/// name as both the phone name and the receiver service, the network kind
/// ("wifi", "wired", "cellular", "other"), the expensive-path flag and this
/// build's protocol version; tailnet addresses only when there are any.
pub fn receiver_hello(
    receiver_id: &str,
    advertised_name: &str,
    network: &str,
    expensive_path: bool,
    tailnet_addresses: Vec<String>,
) -> PhoneHello {
    let mut hello = PhoneHello::new(receiver_id, advertised_name, advertised_name);
    hello.network = Some(network.to_owned());
    hello.expensive_path = Some(expensive_path);
    hello.tailnet_addresses = if tailnet_addresses.is_empty() { None } else { Some(tailnet_addresses) };
    hello.protocol_version = Some(ControlProtocol::VERSION);
    hello
}

/// What the client reports.
#[allow(clippy::large_enum_variant)] // A few events per second; boxing buys nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlEvent {
    /// Connected and the hello was sent.
    Connected { peer: SocketAddr, kind: NetworkAddressKind },
    /// A decoded Mac → receiver message (`status`, `nowPlaying`, `claim`,
    /// `micStart`, `micStop`).
    Message(ControlMessage),
    /// The Mac runs another protocol version (update one of the apps).
    Incompatible(i64),
    /// The peer address is outside the LAN, tailnet and loopback.
    Refused(SocketAddr),
    /// A connection ended, or an attempt failed. A reconnect follows.
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    NotConnected,
    /// The Mac's `status.protocolVersion` (None: no status yet) is below
    /// the version that introduced the message.
    UnsupportedByPeer { required: i64, peer: Option<i64> },
    Io(io::ErrorKind),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::NotConnected => write!(f, "control connection is not up"),
            SendError::UnsupportedByPeer { required, peer } => {
                write!(f, "the Mac speaks control version {peer:?}, the message needs {required}")
            }
            SendError::Io(kind) => write!(f, "control write failed: {kind}"),
        }
    }
}

impl std::error::Error for SendError {}

struct Wake {
    stop: bool,
    retry_now: bool,
}

struct ClientInner {
    config: ControlClientConfig,
    hello: Mutex<PhoneHello>,
    /// Write half of the live connection.
    writer: Mutex<Option<TcpStream>>,
    /// `protocolVersion` of the latest status (None before the first).
    peer_version: Mutex<Option<i64>>,
    stopping: AtomicBool,
    wake: (Mutex<Wake>, Condvar),
    events: Sender<ControlEvent>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ClientInner {
    fn emit(&self, event: ControlEvent) {
        let _ = self.events.send(event);
    }

    /// Sleeps `delay` unless stopped or asked to retry now; false = stop.
    fn sleep(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        let mut wake = lock(&self.wake.0);
        loop {
            if wake.stop {
                return false;
            }
            if wake.retry_now {
                wake.retry_now = false;
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            wake = self.wake.1.wait_timeout(wake, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// One control client; dropping it closes the connection and stops the thread.
pub struct ControlClient {
    inner: Arc<ClientInner>,
    thread: Option<JoinHandle<()>>,
}

impl ControlClient {
    /// Starts connecting in the background; events arrive on the receiver.
    pub fn start(config: ControlClientConfig) -> io::Result<(Self, Receiver<ControlEvent>)> {
        let (events, receiver) = mpsc::channel();
        let inner = Arc::new(ClientInner {
            hello: Mutex::new(config.hello.clone()),
            config,
            writer: Mutex::new(None),
            peer_version: Mutex::new(None),
            stopping: AtomicBool::new(false),
            wake: (Mutex::new(Wake { stop: false, retry_now: false }), Condvar::new()),
            events,
        });
        let worker = Arc::clone(&inner);
        let thread = std::thread::Builder::new().name("control-client".into()).spawn(move || run(&worker))?;
        Ok((Self { inner, thread: Some(thread) }, receiver))
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.inner.writer).is_some()
    }

    /// `protocolVersion` of the Mac's latest status.
    pub fn peer_protocol_version(&self) -> Option<i64> {
        *lock(&self.inner.peer_version)
    }

    /// Sends one message on the live connection. `media`, `micState` and
    /// `setInternetQuality` are refused unless the Mac's status announced a
    /// version that has them (the gating in `docs/protocol.md`, section 5).
    pub fn send(&self, message: ControlMessage) -> Result<(), SendError> {
        let required = match &message {
            ControlMessage::Media(_) => ControlProtocol::MEDIA_VERSION,
            ControlMessage::MicState(_) => ControlProtocol::MIC_VERSION,
            ControlMessage::SetInternetQuality(_) => ControlProtocol::INTERNET_QUALITY_VERSION,
            _ => ControlProtocol::MINIMUM_VERSION,
        };
        if required > ControlProtocol::MINIMUM_VERSION {
            let peer = self.peer_protocol_version();
            if !matches!(peer, Some(v) if v >= required) {
                return Err(SendError::UnsupportedByPeer { required, peer });
            }
        }
        write_frame(&self.inner, &message.frame())
    }

    /// "Use this Mac": the Mac switches its output to us and streams here.
    pub fn connect(&self) -> Result<(), SendError> {
        self.send(ControlMessage::Connect)
    }

    /// Stop streaming here; the Mac restores its previous output.
    pub fn disconnect(&self) -> Result<(), SendError> {
        self.send(ControlMessage::Disconnect)
    }

    /// Like `disconnect`, because another Mac (named) took this receiver over.
    pub fn release(&self, by_name: impl Into<String>) -> Result<(), SendError> {
        self.send(ControlMessage::Release { by_name: by_name.into() })
    }

    /// Volume of the Mac's virtual output device, 0...1.
    pub fn set_volume(&self, volume: f32) -> Result<(), SendError> {
        self.send(ControlMessage::SetVolume(volume))
    }

    pub fn set_muted(&self, muted: bool) -> Result<(), SendError> {
        self.send(ControlMessage::SetMuted(muted))
    }

    /// LAN quality of the Mac's encoder.
    pub fn set_quality(&self, quality: StreamQuality) -> Result<(), SendError> {
        self.send(ControlMessage::SetQuality(quality))
    }

    /// Internet-profile quality (Mac version 5 and later).
    pub fn set_internet_quality(&self, quality: InternetQuality) -> Result<(), SendError> {
        self.send(ControlMessage::SetInternetQuality(quality))
    }

    /// A Now Playing command (Mac version 2 and later).
    pub fn media(&self, command: MediaCommand) -> Result<(), SendError> {
        self.send(ControlMessage::Media(command))
    }

    /// Replaces the hello and sends it again when connected (receiver
    /// renamed, network or tailnet addresses changed).
    pub fn update_hello(&self, hello: PhoneHello) -> Result<(), SendError> {
        *lock(&self.inner.hello) = hello.clone();
        write_frame(&self.inner, &ControlMessage::Hello(hello).frame())
    }

    /// Ends a pending reconnect delay now (the Mac was browsed again).
    pub fn retry_now(&self) {
        let mut wake = lock(&self.inner.wake.0);
        wake.retry_now = true;
        self.inner.wake.1.notify_all();
    }

    /// Closes the connection and joins the thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.inner.stopping.store(true, Ordering::Relaxed);
        {
            let mut wake = lock(&self.inner.wake.0);
            wake.stop = true;
            self.inner.wake.1.notify_all();
        }
        if let Some(stream) = lock(&self.inner.writer).as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn write_frame(inner: &ClientInner, frame: &[u8]) -> Result<(), SendError> {
    let mut writer = lock(&inner.writer);
    let stream = writer.as_mut().ok_or(SendError::NotConnected)?;
    stream.write_all(frame).map_err(|e| SendError::Io(e.kind()))
}

enum SessionEnd {
    NeverConnected,
    Closed,
    Incompatible,
}

fn run(inner: &ClientInner) {
    let policy = inner.config.reconnect;
    let mut failure_delay = policy.initial;
    while !inner.stopping.load(Ordering::Relaxed) {
        let end = session(inner);
        inner.emit(ControlEvent::Disconnected);
        let delay = match end {
            SessionEnd::Incompatible => policy.after_incompatible,
            SessionEnd::Closed => {
                failure_delay = policy.next(policy.initial);
                policy.initial
            }
            SessionEnd::NeverConnected => {
                let delay = failure_delay;
                failure_delay = policy.next(failure_delay);
                delay
            }
        };
        if !inner.sleep(delay) {
            break;
        }
    }
}

fn configure(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    // Swift: keepalive idle 2 s, interval 1 s, 3 probes.
    let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(2));
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let keepalive = keepalive.with_interval(Duration::from_secs(1)).with_retries(3);
    SockRef::from(stream).set_tcp_keepalive(&keepalive)
}

/// One connection: connect, check trust, hello, read until it ends.
fn session(inner: &ClientInner) -> SessionEnd {
    let config = &inner.config;
    let Some(mut stream) = config
        .target
        .candidates()
        .into_iter()
        .find_map(|address| TcpStream::connect_timeout(&address, config.connect_timeout).ok())
    else {
        return SessionEnd::NeverConnected;
    };
    let Ok(peer) = stream.peer_addr() else {
        return SessionEnd::NeverConnected;
    };
    let kind = NetworkAddress::kind_of(peer.ip());
    if !NetworkAddress::is_trusted_for_control(Some(kind)) {
        let _ = stream.shutdown(Shutdown::Both);
        inner.emit(ControlEvent::Refused(peer));
        return SessionEnd::NeverConnected;
    }
    if configure(&stream).is_err() {
        return SessionEnd::NeverConnected;
    }
    {
        // The hello goes out before any other writer can see the stream.
        let Ok(mut writer) = stream.try_clone() else {
            return SessionEnd::NeverConnected;
        };
        let hello = lock(&inner.hello).clone();
        let mut slot = lock(&inner.writer);
        if writer.write_all(&ControlMessage::Hello(hello).frame()).is_err() {
            return SessionEnd::NeverConnected;
        }
        *slot = Some(writer);
    }
    *lock(&inner.peer_version) = None;
    inner.emit(ControlEvent::Connected { peer, kind });
    let end = read_messages(inner, &mut stream);
    if let Some(writer) = lock(&inner.writer).take() {
        let _ = writer.shutdown(Shutdown::Both);
    }
    end
}

fn read_messages(inner: &ClientInner, stream: &mut TcpStream) -> SessionEnd {
    let mut decoder = ControlFrameDecoder::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut last_message = Instant::now();
    loop {
        if inner.stopping.load(Ordering::Relaxed) {
            return SessionEnd::Closed;
        }
        let length = match stream.read(&mut buffer) {
            Ok(0) => return SessionEnd::Closed,
            Ok(length) => length,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if last_message.elapsed() > inner.config.stale_after {
                    return SessionEnd::Closed;
                }
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return SessionEnd::Closed,
        };
        // Too large or zero-length frame: fatal, close the connection.
        let Ok(payloads) = decoder.append(&buffer[..length]) else {
            return SessionEnd::Closed;
        };
        for payload in payloads {
            match ControlMessage::decode(&payload) {
                Ok(message) => {
                    last_message = Instant::now();
                    if let ControlMessage::Status(status) = &message {
                        *lock(&inner.peer_version) = Some(status.protocol_version.unwrap_or(1));
                    }
                    inner.emit(ControlEvent::Message(message));
                }
                Err(ControlProtocolError::VersionMismatch(version)) => {
                    inner.emit(ControlEvent::Incompatible(version));
                    return SessionEnd::Incompatible;
                }
                // A malformed frame is skipped; the length prefix keeps step.
                Err(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn candidates_put_ipv4_first_and_link_local_last() {
        let instance = ServiceInstance {
            service_type: "_macaudiosrc._tcp".into(),
            instance_name: "Mac".into(),
            host_name: "mac.local.".into(),
            addresses: vec![
                IpAddr::V6("fe80::1".parse::<Ipv6Addr>().unwrap()),
                IpAddr::V6("fd00::2".parse::<Ipv6Addr>().unwrap()),
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)),
            ],
            port: 49001,
            txt: vec![],
        };
        let ips: Vec<String> =
            ControlTarget::Service(instance).candidates().iter().map(|a| a.ip().to_string()).collect();
        assert_eq!(ips, ["192.168.1.2", "fd00::2", "fe80::1"]);
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let policy = ReconnectPolicy::default();
        let mut delay = policy.initial;
        let mut seen = vec![];
        for _ in 0..6 {
            seen.push(delay.as_secs());
            delay = policy.next(delay);
        }
        assert_eq!(seen, [2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn hello_has_the_ios_fields() {
        let hello = receiver_hello("id-1", "Desk PC 7KQ2", "wired", false, vec![]);
        assert_eq!(hello.receiver_service, "Desk PC 7KQ2");
        assert_eq!(hello.phone_name, "Desk PC 7KQ2");
        assert_eq!(hello.network.as_deref(), Some("wired"));
        assert_eq!(hello.expensive_path, Some(false));
        assert_eq!(hello.tailnet_addresses, None);
        assert_eq!(hello.protocol_version, Some(ControlProtocol::VERSION));
    }
}
