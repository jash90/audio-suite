//! The sender's control listener: port of the Swift Mac sender's
//! `ControlServer` (Apps/Sender-macOS/Network/ControlServer.swift).
//!
//! TCP on port 49001, or any free port when it is taken (Bonjour carries the
//! real one). One dual-stack IPv6 socket, so a port held on either family
//! counts as taken. Connections from addresses that are neither loopback,
//! LAN nor tailnet are closed at once (`NetworkAddress::is_trusted_for_control`).
//! Each session reads length-prefixed `ControlProtocol` frames: a fatal
//! framing error or a protocol-version mismatch closes it, a malformed frame
//! is skipped. TCP keepalive idle 2 s, interval 1 s, 3 probes, no delay
//! (Swift `makeListener`).
//!
//! Events arrive on a channel; `send` and `close` may be called from any
//! thread. Advertising (`_macaudiosrc._tcp`) is the owner's job, with the
//! port from [`ControlServer::port`].

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use bridge_proto::control::{ControlMessage, ControlProtocolError};
use bridge_proto::framing::ControlFrameDecoder;
use bridge_proto::trust::NetworkAddress;
use socket2::{Domain, Protocol, SockAddr, SockRef, Socket, TcpKeepalive, Type};

use crate::sender_control::SessionId;

/// How often the threads look at the stop flag.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[allow(clippy::large_enum_variant)] // Short-lived, one per message.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerEvent {
    /// A trusted peer connected (IPv4-mapped addresses are unmapped; a
    /// link-local IPv6 peer keeps its scope id).
    Opened(SessionId, SocketAddr),
    Message(SessionId, ControlMessage),
    /// A frame that did not decode (for the event log): a malformed one is
    /// skipped, a version mismatch closes the session.
    Rejected(SessionId, ControlProtocolError),
    Closed(SessionId),
}

type Sessions = Arc<Mutex<HashMap<SessionId, TcpStream>>>;

pub struct ControlServer {
    port: u16,
    stop: Arc<AtomicBool>,
    sessions: Sessions,
    accept_thread: Option<JoinHandle<()>>,
}

fn lock(sessions: &Sessions) -> std::sync::MutexGuard<'_, HashMap<SessionId, TcpStream>> {
    sessions.lock().unwrap_or_else(|e| e.into_inner())
}

fn listener(address: SocketAddr) -> io::Result<TcpListener> {
    let domain = if address.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&SockAddr::from(address))?;
    socket.listen(16)?;
    let listener: TcpListener = socket.into();
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// `[::]:port` dual-stack, else IPv4 alone (no IPv6 on this host).
fn bind(port: u16) -> io::Result<TcpListener> {
    match listener(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
        Ok(l) => Ok(l),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(e),
        Err(_) => listener(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))),
    }
}

fn configure(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(2));
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let keepalive = keepalive.with_interval(Duration::from_secs(1)).with_retries(3);
    SockRef::from(stream).set_tcp_keepalive(&keepalive)
}

impl ControlServer {
    /// Listens on `preferred_port` (any free port if it is taken or 0).
    pub fn start(preferred_port: u16) -> io::Result<(Self, Receiver<ServerEvent>)> {
        let listener = match bind(preferred_port) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && preferred_port != 0 => bind(0)?,
            Err(e) => return Err(e),
        };
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let sessions: Sessions = Arc::default();
        let (tx, rx) = mpsc::channel();
        let accept_thread = {
            let (stop, sessions) = (Arc::clone(&stop), Arc::clone(&sessions));
            std::thread::Builder::new()
                .name("control-server".into())
                .spawn(move || accept_loop(&listener, &stop, &sessions, &tx))?
        };
        Ok((Self { port, stop, sessions, accept_thread: Some(accept_thread) }, rx))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Sends one framed message; a failed write closes the session (its
    /// reader reports `Closed`).
    pub fn send(&self, id: SessionId, message: &ControlMessage) {
        let frame = message.frame();
        let mut sessions = lock(&self.sessions);
        if let Some(stream) = sessions.get_mut(&id) {
            if stream.write_all(&frame).is_err() {
                let _ = stream.shutdown(Shutdown::Both);
                sessions.remove(&id);
            }
        }
    }

    pub fn close(&self, id: SessionId) {
        if let Some(stream) = lock(&self.sessions).remove(&id) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for (_, stream) in lock(&self.sessions).drain() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: &TcpListener, stop: &Arc<AtomicBool>, sessions: &Sessions, events: &Sender<ServerEvent>) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let mut readers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let peer = crate::udp_sender::canonical(peer);
                if !NetworkAddress::is_trusted_for_control(Some(NetworkAddress::kind_of(peer.ip()))) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let Ok(writer) = configure(&stream).and_then(|_| stream.try_clone()) else { continue };
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                lock(sessions).insert(id, writer);
                if events.send(ServerEvent::Opened(id, peer)).is_err() {
                    break;
                }
                let (stop, sessions, events) = (Arc::clone(stop), Arc::clone(sessions), events.clone());
                if let Ok(thread) = std::thread::Builder::new()
                    .name(format!("control-session-{id}"))
                    .spawn(move || session_loop(id, stream, &stop, &sessions, &events))
                {
                    readers.push(thread);
                }
                readers.retain(|t| !t.is_finished());
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL_INTERVAL),
            Err(_) => std::thread::sleep(POLL_INTERVAL),
        }
    }
    for thread in readers {
        let _ = thread.join();
    }
}

fn session_loop(
    id: SessionId,
    mut stream: TcpStream,
    stop: &AtomicBool,
    sessions: &Sessions,
    events: &Sender<ServerEvent>,
) {
    let mut decoder = ControlFrameDecoder::new();
    let mut buffer = vec![0u8; 65_536];
    'read: while !stop.load(Ordering::SeqCst) && lock(sessions).contains_key(&id) {
        let n = match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let payloads = match decoder.append(&buffer[..n]) {
            Ok(payloads) => payloads,
            Err(error) => {
                let _ = events.send(ServerEvent::Rejected(id, error));
                break;
            }
        };
        for payload in payloads {
            match ControlMessage::decode(&payload) {
                Ok(message) => {
                    if events.send(ServerEvent::Message(id, message)).is_err() {
                        break 'read;
                    }
                }
                Err(error) => {
                    let closes = matches!(error, ControlProtocolError::VersionMismatch(_));
                    // Malformed frame: skipped, the length prefix keeps us in step.
                    if events.send(ServerEvent::Rejected(id, error)).is_err() || closes {
                        break 'read;
                    }
                }
            }
        }
    }
    if let Some(stream) = lock(sessions).remove(&id) {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let _ = events.send(ServerEvent::Closed(id));
}
