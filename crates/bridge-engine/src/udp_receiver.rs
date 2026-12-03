//! UDP side of the receiver (Swift `UDPReceiver`): binds the audio port,
//! decodes playback datagrams into the jitter buffer and sends keepalives
//! back to every sender that is streaming.
//!
//! Two sockets share one port: IPv4 and IPv6 (`IPV6_V6ONLY`), which works the
//! same way on Windows, Linux and macOS. The preferred port is 49000
//! (`ReceiverService::PREFERRED_PORT`); when it is taken, both sockets move to
//! one ephemeral port and [`UdpReceiver::port`] reports it for the
//! advertisement. Each socket has its own receive thread, and one more thread
//! sends the keepalives. None of this is on the realtime audio path, so
//! the threads share state behind a mutex.

use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use audio_io::Clock;
use bridge_core::{AudioCodec, AudioDatagram, AudioFormat, AudioPacketFlags, JitterBuffer, JitterLatencyMode, StreamProfile};
use bridge_proto::arbiter::{Admission, SourceGate, SourceGateMode};
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::quality::{ProfileFollower, StreamProfileExt};
use bridge_proto::selection::ReceiverService;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::voice_socket::{voice_marking, VoiceMarking};

/// Largest Opus packet (`OpusSettings.maxPacketBytes`).
const OPUS_MAX_PACKET_BYTES: usize = 1275;
/// Largest datagram read; anything longer is truncated and then fails to decode.
const RECEIVE_BUFFER_BYTES: usize = 2048;
/// How often blocked threads look at the stop flag.
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Hard receive errors in a row (no datagram and no timeout between them)
/// after which the socket counts as dead: its receive thread ends and
/// [`UdpReceiver::receive_failed`] turns true. With the backoff below that
/// is about half a second of nothing but errors.
const DEAD_SOCKET_ERRORS: u32 = 12;
/// Longest pause between two failed receives.
const MAX_ERROR_BACKOFF: Duration = Duration::from_millis(100);
/// Attempts to find an ephemeral port that is free on both families.
const EPHEMERAL_BIND_ATTEMPTS: usize = 16;

/// Called on a receive thread when the gate adopted a stream by itself.
pub type SourceAdoptedCallback = Box<dyn Fn(u32) + Send + Sync>;

/// Settings of [`UdpReceiver::start`].
pub struct UdpReceiverConfig {
    /// First port to try; `0` takes an ephemeral port right away.
    pub preferred_port: u16,
    /// Also listen on IPv6 (skipped quietly when the host has no IPv6).
    pub ipv6: bool,
    /// Keepalive flag: this receiver is on an expensive path (the Mac then
    /// uses the WAN profile).
    pub expensive_path: bool,
    /// Latency mode the jitter configs are built for on a profile switch.
    pub latency_mode: JitterLatencyMode,
    /// Send keepalives (Swift `receiverKeepaliveEnabled`).
    pub keepalives: bool,
    /// Initial source gate (default: adopt any stream).
    pub gate_mode: SourceGateMode,
    pub on_source_adopted: Option<SourceAdoptedCallback>,
}

impl Default for UdpReceiverConfig {
    fn default() -> Self {
        Self {
            preferred_port: ReceiverService::PREFERRED_PORT,
            ipv6: true,
            expensive_path: false,
            latency_mode: JitterLatencyMode::Balanced,
            keepalives: true,
            gate_mode: SourceGateMode::AdoptAny { excluding: BTreeSet::new() },
            on_source_adopted: None,
        }
    }
}

/// Counters since start, read with relaxed atomics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UdpReceiverCounters {
    /// Accepted audio datagrams and their UDP payload bytes.
    pub datagrams: u64,
    pub bytes: u64,
    /// Not a valid playback datagram, or a payload size wrong for its codec.
    pub malformed: u64,
    /// Dropped because another source is active.
    pub foreign: u64,
    /// Mic datagrams (version 5) and keepalives, which a receiver ignores.
    pub ignored: u64,
    /// Keepalive datagrams sent.
    pub keepalives_sent: u64,
}

#[derive(Default)]
struct Counters {
    datagrams: AtomicU64,
    bytes: AtomicU64,
    malformed: AtomicU64,
    foreign: AtomicU64,
    ignored: AtomicU64,
    keepalives_sent: AtomicU64,
}

impl Counters {
    fn add(counter: &AtomicU64, value: u64) {
        counter.fetch_add(value, Ordering::Relaxed);
    }

    fn snapshot(&self) -> UdpReceiverCounters {
        UdpReceiverCounters {
            datagrams: self.datagrams.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            foreign: self.foreign.load(Ordering::Relaxed),
            ignored: self.ignored.load(Ordering::Relaxed),
            keepalives_sent: self.keepalives_sent.load(Ordering::Relaxed),
        }
    }
}

/// A sender flow: its address, which socket it arrived on, and when it last
/// delivered an accepted datagram.
#[derive(Clone, Copy, Debug)]
struct Peer {
    address: SocketAddr,
    first_seen: f64,
    last_packet_arrival: f64,
    source_tag: u32,
}

/// State shared by the receive threads and the keepalive thread.
struct Shared {
    gate: SourceGate,
    follower: ProfileFollower,
    latency_mode: JitterLatencyMode,
    keepalive_interval: f64,
    peers: Vec<Peer>,
    last_packet_arrival: Option<f64>,
    max_inter_arrival_gap: f64,
    /// Sender of the newest accepted datagram.
    current_sender: Option<SocketAddr>,
}

struct Inner {
    jitter_buffer: Arc<JitterBuffer>,
    clock: Arc<dyn Clock>,
    shared: Mutex<Shared>,
    counters: Counters,
    profile: AtomicU8,
    keepalive_flags: AtomicU8,
    on_source_adopted: Option<SourceAdoptedCallback>,
    stopping: AtomicBool,
    /// A receive thread gave up on its socket (see `DEAD_SOCKET_ERRORS`).
    receive_failed: AtomicBool,
    /// Test hook: every receive fails until the next rebind.
    fail_receives: AtomicBool,
    /// Wakes the keepalive thread on stop.
    wake: (Mutex<()>, Condvar),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The running receiver. Dropping it stops the threads.
pub struct UdpReceiver {
    inner: Arc<Inner>,
    port: u16,
    ipv6: bool,
    keepalives: bool,
    local_addresses: Vec<SocketAddr>,
    /// The bound sockets, for replies on a sender's flow (the phone mic).
    sockets: Vec<Arc<UdpSocket>>,
    threads: Vec<JoinHandle<()>>,
}

impl UdpReceiver {
    /// Sender flows that delivered nothing for this long are forgotten.
    pub const IDLE_PEER_TIMEOUT: f64 = 30.0;
    /// Keepalives go only to senders that delivered within this window.
    pub const KEEPALIVE_ACTIVITY_WINDOW: f64 = 1.0;

    /// Binds the sockets and starts the threads.
    pub fn start(jitter_buffer: Arc<JitterBuffer>, clock: Arc<dyn Clock>, config: UdpReceiverConfig) -> io::Result<Self> {
        let sockets = bind_sockets(config.preferred_port, config.ipv6)?;
        let port = sockets[0].local_addr()?.port();
        let local_addresses = sockets.iter().filter_map(|s| s.local_addr().ok()).collect();
        let flags = if config.expensive_path { KeepaliveFlags::EXPENSIVE_PATH } else { KeepaliveFlags::NONE };
        let inner = Arc::new(Inner {
            jitter_buffer,
            clock,
            shared: Mutex::new(Shared {
                gate: SourceGate::new(config.gate_mode),
                follower: ProfileFollower::new(),
                latency_mode: config.latency_mode,
                keepalive_interval: StreamProfile::Lan.keepalive_interval(),
                peers: Vec::new(),
                last_packet_arrival: None,
                max_inter_arrival_gap: 0.0,
                current_sender: None,
            }),
            counters: Counters::default(),
            profile: AtomicU8::new(StreamProfile::Lan as u8),
            keepalive_flags: AtomicU8::new(flags.0),
            on_source_adopted: config.on_source_adopted,
            stopping: AtomicBool::new(false),
            receive_failed: AtomicBool::new(false),
            fail_receives: AtomicBool::new(false),
            wake: (Mutex::new(()), Condvar::new()),
        });
        let mut receiver = Self {
            inner,
            port,
            ipv6: config.ipv6,
            keepalives: config.keepalives,
            local_addresses,
            sockets: sockets.into_iter().map(Arc::new).collect(),
            threads: Vec::new(),
        };
        receiver.spawn_threads()?;
        Ok(receiver)
    }

    fn spawn_threads(&mut self) -> io::Result<()> {
        for socket in &self.sockets {
            let inner = Arc::clone(&self.inner);
            let socket = Arc::clone(socket);
            self.threads.push(
                std::thread::Builder::new()
                    .name("udp-receive".into())
                    .spawn(move || receive_loop(&inner, &socket))?,
            );
        }
        if self.keepalives {
            let inner = Arc::clone(&self.inner);
            let sockets = self.sockets.clone();
            self.threads.push(
                std::thread::Builder::new()
                    .name("udp-keepalive".into())
                    .spawn(move || keepalive_loop(&inner, &sockets))?,
            );
        }
        Ok(())
    }

    /// True once a receive thread gave up on its socket after a run of
    /// hard errors (iOS can reclaim a suspended app's sockets). Nothing is
    /// received until [`UdpReceiver::rebind`].
    pub fn receive_failed(&self) -> bool {
        self.inner.receive_failed.load(Ordering::Acquire)
    }

    /// Closes the sockets and binds new ones, on the same port when it is
    /// free (else any free port: check [`UdpReceiver::port`] and advertise
    /// it again). The gate, the known senders, the profile and the counters
    /// carry over. On an error nothing is bound and
    /// [`UdpReceiver::receive_failed`] stays true, so the owner can retry.
    pub fn rebind(&mut self) -> io::Result<()> {
        self.shutdown();
        // The old sockets close here (their threads are joined), so the
        // port is free for the new ones.
        self.sockets.clear();
        self.inner.receive_failed.store(true, Ordering::Release);
        let sockets = bind_sockets(self.port, self.ipv6)?;
        self.port = sockets[0].local_addr()?.port();
        self.local_addresses = sockets.iter().filter_map(|s| s.local_addr().ok()).collect();
        self.sockets = sockets.into_iter().map(Arc::new).collect();
        self.inner.fail_receives.store(false, Ordering::Relaxed);
        self.inner.stopping.store(false, Ordering::Relaxed);
        self.inner.receive_failed.store(false, Ordering::Release);
        if let Err(error) = self.spawn_threads() {
            self.shutdown();
            self.sockets.clear();
            self.inner.receive_failed.store(true, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }

    /// Test hook: makes every receive fail as on a reclaimed socket, until
    /// the next [`UdpReceiver::rebind`].
    #[doc(hidden)]
    pub fn inject_receive_failure(&self) {
        self.inner.fail_receives.store(true, Ordering::Relaxed);
    }

    /// The bound port (advertise this one).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The bound socket addresses (IPv4 first, then IPv6 when available).
    pub fn local_addresses(&self) -> &[SocketAddr] {
        &self.local_addresses
    }

    pub fn counters(&self) -> UdpReceiverCounters {
        self.inner.counters.snapshot()
    }

    /// The stream profile of the current stream (from the datagram marks).
    pub fn profile(&self) -> StreamProfile {
        if self.inner.profile.load(Ordering::Relaxed) == StreamProfile::Wan as u8 {
            StreamProfile::Wan
        } else {
            StreamProfile::Lan
        }
    }

    /// Sender address of the newest accepted datagram.
    pub fn current_sender(&self) -> Option<SocketAddr> {
        lock(&self.inner.shared).current_sender
    }

    /// Seconds since the last accepted datagram carrying a primary.
    pub fn seconds_since_last_audio(&self) -> Option<f64> {
        let last = lock(&self.inner.shared).last_packet_arrival?;
        Some(self.inner.clock.now() - last)
    }

    /// Largest gap between consecutive accepted packets since the last call
    /// (the Wi-Fi power-save burst signature), then resets it.
    pub fn take_max_inter_arrival_gap_seconds(&self) -> f64 {
        std::mem::take(&mut lock(&self.inner.shared).max_inter_arrival_gap)
    }

    /// Sets the keepalive's expensive-path flag (cellular / hotspot).
    pub fn set_expensive_path(&self, expensive: bool) {
        let flags = if expensive { KeepaliveFlags::EXPENSIVE_PATH } else { KeepaliveFlags::NONE };
        self.inner.keepalive_flags.store(flags.0, Ordering::Relaxed);
    }

    /// Latency mode for later profile retunes.
    pub fn set_latency_mode(&self, mode: JitterLatencyMode) {
        lock(&self.inner.shared).latency_mode = mode;
    }

    /// Which source tags are let through (from the `SourceArbiter`).
    pub fn set_gate_mode(&self, mode: SourceGateMode) {
        lock(&self.inner.shared).gate.set_mode(mode);
    }

    /// Sends `datagrams` back on the flow of the sender whose stream carries
    /// `source_tag` (the reply direction of its stream, like the keepalives:
    /// no new port, works through NAT and the tailnet). Swift
    /// `UDPReceiver.sendMic`: the phone's mic datagrams to the Mac that
    /// asked for them. Of several flows with that tag, the one that
    /// delivered last. Returns false, sending nothing, when no known flow
    /// carries the tag (that Mac is not streaming here).
    pub fn send_to_source(&self, datagrams: &[Vec<u8>], source_tag: u32) -> bool {
        let Some((socket, target)) = self.reply_route(source_tag) else { return false };
        for datagram in datagrams {
            // Like the keepalives: a failed send is not worth a log line.
            let _ = socket.send_to(datagram, target);
        }
        true
    }

    /// The socket and address [`UdpReceiver::send_to_source`] uses for
    /// `source_tag`.
    fn reply_route(&self, source_tag: u32) -> Option<(&Arc<UdpSocket>, SocketAddr)> {
        let target = {
            let shared = lock(&self.inner.shared);
            shared
                .peers
                .iter()
                .filter(|p| p.source_tag == source_tag)
                .max_by(|a, b| a.last_packet_arrival.total_cmp(&b.last_packet_arrival))
                .map(|p| p.address)
        }?;
        Some((socket_for(&self.sockets, target)?, target))
    }

    /// The voice service class each bound socket carries, read back from
    /// the OS (IPv4 first).
    pub fn voice_markings(&self) -> Vec<VoiceMarking> {
        self.sockets.iter().map(|socket| voice_marking(socket)).collect()
    }

    /// The voice service class of the socket the replies to `source_tag`
    /// (the phone mic) leave from; `None` when no flow carries the tag.
    pub fn reply_voice_marking(&self, source_tag: u32) -> Option<VoiceMarking> {
        self.reply_route(source_tag).map(|(socket, _)| voice_marking(socket))
    }

    /// Stops and joins the threads.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.inner.stopping.store(true, Ordering::Relaxed);
        {
            let _guard = lock(&self.inner.wake.0);
            self.inner.wake.1.notify_all();
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for UdpReceiver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// MARK: - Binding

fn udp_socket(address: SocketAddr) -> io::Result<UdpSocket> {
    let domain = if address.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // The Swift listener's `.interactiveVoice`: playback in, keepalives and
    // the phone mic out, on every bind (first, ephemeral, rebind).
    crate::voice_socket::mark_voice(&socket, address.is_ipv6());
    // No SO_REUSEADDR: a port another process holds must fail to bind.
    socket.bind(&SockAddr::from(address))?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(POLL_INTERVAL))?;
    Ok(socket)
}

fn bind_pair(port: u16, ipv6: bool) -> io::Result<Vec<UdpSocket>> {
    let v4 = udp_socket(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?;
    let mut sockets = vec![v4];
    if ipv6 {
        let port = sockets[0].local_addr()?.port();
        match udp_socket(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
            Ok(v6) => sockets.push(v6),
            // The port is taken on IPv6 only: the caller picks another one.
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => return Err(e),
            // No IPv6 on this host: run on IPv4 alone.
            Err(_) => {}
        }
    }
    Ok(sockets)
}

/// The preferred port on both families, else one ephemeral port on both.
fn bind_sockets(preferred_port: u16, ipv6: bool) -> io::Result<Vec<UdpSocket>> {
    if preferred_port != 0 {
        match bind_pair(preferred_port, ipv6) {
            Ok(sockets) => return Ok(sockets),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e),
        }
    }
    let mut last_error = io::Error::from(io::ErrorKind::AddrInUse);
    for _ in 0..EPHEMERAL_BIND_ATTEMPTS {
        match bind_pair(0, ipv6) {
            Ok(sockets) => return Ok(sockets),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => last_error = e,
            Err(e) => return Err(e),
        }
    }
    Err(last_error)
}

// MARK: - Receive

fn receive_loop(inner: &Inner, socket: &UdpSocket) {
    // The Swift receiver's queue was `.userInteractive`. It also keeps the
    // jitter buffer's lock, which `insert` takes here, from being held by a
    // thread parked on an efficiency core while the render callback tries it.
    crate::thread_qos::raise_to_user_interactive();
    let mut buffer = [0u8; RECEIVE_BUFFER_BYTES];
    let mut errors = 0u32;
    while !inner.stopping.load(Ordering::Relaxed) {
        let received = if inner.fail_receives.load(Ordering::Relaxed) {
            Err(io::Error::other("injected receive failure"))
        } else {
            socket.recv_from(&mut buffer)
        };
        match received {
            Ok((length, from)) => {
                errors = 0;
                if ingest(inner, &buffer[..length], from) {
                    Counters::add(&inner.counters.datagrams, 1);
                    Counters::add(&inner.counters.bytes, length as u64);
                }
            }
            // A timeout means the socket works: it just had nothing.
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => errors = 0,
            // ICMP port unreachable from a vanished sender (Windows reports it
            // on the next receive) is transient and followed by a timeout or a
            // datagram. Only an unbroken run of errors means a dead socket.
            Err(_) => {
                errors += 1;
                if errors >= DEAD_SOCKET_ERRORS {
                    inner.receive_failed.store(true, Ordering::Release);
                    return;
                }
                std::thread::sleep(error_backoff(errors));
            }
        }
    }
}

/// 1, 2, 4 … ms after the first, second, third … error in a row, at most
/// `MAX_ERROR_BACKOFF`.
fn error_backoff(errors: u32) -> Duration {
    Duration::from_millis(1 << errors.saturating_sub(1).min(7)).min(MAX_ERROR_BACKOFF)
}

/// A mic datagram (`MABA`, version 5) or a keepalive: not for a receiver.
fn is_ignored(data: &[u8]) -> bool {
    if ReceiverKeepalive::decode(data).is_some() {
        return true;
    }
    data.len() > 4 && data[..4] == AudioDatagram::MAGIC.to_be_bytes() && data[4] == 5
}

fn valid_payload_sizes(datagram: &AudioDatagram) -> bool {
    let opus_max = OPUS_MAX_PACKET_BYTES.min(JitterBuffer::MAX_FRAME_PAYLOAD_BYTES);
    datagram.entries.iter().all(|entry| match datagram.codec {
        AudioCodec::Pcm16 => entry.payload.len() == AudioFormat::PCM16_FRAME_BYTES,
        AudioCodec::Opus => (1..=opus_max).contains(&entry.payload.len()),
    })
}

/// Decodes one datagram and buffers every frame it carries; true when it
/// was an accepted audio datagram (Swift `UDPReceiver.ingest`).
fn ingest(inner: &Inner, data: &[u8], from: SocketAddr) -> bool {
    if is_ignored(data) {
        Counters::add(&inner.counters.ignored, 1);
        return false;
    }
    let datagram = match AudioDatagram::decode(data) {
        Ok(datagram) if valid_payload_sizes(&datagram) => datagram,
        _ => {
            Counters::add(&inner.counters.malformed, 1);
            return false;
        }
    };
    let mut shared = lock(&inner.shared);
    let (new_stream, adopted) = match shared.gate.admit(datagram.source, datagram.has_primary()) {
        Admission::Accept { new_stream, adopted } => (new_stream, adopted),
        Admission::Drop => {
            Counters::add(&inner.counters.foreign, 1);
            return false;
        }
    };
    let arrival = inner.clock.now();
    let mut packets = datagram.packets();
    if new_stream {
        // Another Mac's stream (or the first one): a fresh sequence space.
        // Reset the buffer once, on the oldest primary of the group.
        if let Some(packet) = packets.iter_mut().find(|p| !p.is_redundant) {
            packet.flags = AudioPacketFlags(packet.flags.0 | AudioPacketFlags::DISCONTINUITY.0);
        }
        shared.follower.reset();
    }
    if let Some(profile) = shared.follower.observe(datagram.profile, datagram.sequence) {
        // LAN <-> WAN: retune in place before this datagram's frames go in.
        inner.jitter_buffer.retune(profile.jitter_config(shared.latency_mode));
        inner.profile.store(profile as u8, Ordering::Relaxed);
        shared.keepalive_interval = profile.keepalive_interval();
    }
    if packets.iter().any(|p| !p.is_redundant) {
        if let Some(last) = shared.last_packet_arrival {
            shared.max_inter_arrival_gap = shared.max_inter_arrival_gap.max(arrival - last);
        }
        shared.last_packet_arrival = Some(arrival);
    }
    for packet in &packets {
        inner.jitter_buffer.insert(packet, arrival);
    }
    match shared.peers.iter_mut().find(|p| p.address == from) {
        Some(peer) => {
            peer.last_packet_arrival = arrival;
            peer.source_tag = datagram.source;
        }
        None => shared.peers.push(Peer {
            address: from,
            first_seen: arrival,
            last_packet_arrival: arrival,
            source_tag: datagram.source,
        }),
    }
    shared.current_sender = Some(from);
    drop(shared);
    if adopted {
        if let Some(callback) = &inner.on_source_adopted {
            callback(datagram.source);
        }
    }
    true
}

// MARK: - Keepalive

/// The bound socket of `target`'s address family.
fn socket_for(sockets: &[Arc<UdpSocket>], target: SocketAddr) -> Option<&Arc<UdpSocket>> {
    sockets.iter().find(|s| s.local_addr().is_ok_and(|a| a.is_ipv4() == target.is_ipv4()))
}

fn keepalive_loop(inner: &Inner, sockets: &[Arc<UdpSocket>]) {
    crate::thread_qos::raise_to_user_interactive();
    loop {
        let interval = lock(&inner.shared).keepalive_interval;
        {
            let guard = lock(&inner.wake.0);
            if inner.stopping.load(Ordering::Relaxed) {
                return;
            }
            let _ = inner.wake.1.wait_timeout(guard, Duration::from_secs_f64(interval));
        }
        if inner.stopping.load(Ordering::Relaxed) {
            return;
        }
        send_keepalives(inner, sockets);
    }
}

/// One keepalive per sender that delivered within the last second; also
/// forgets senders idle for 30 s (Swift `sendKeepaliveIfStreaming`).
fn send_keepalives(inner: &Inner, sockets: &[Arc<UdpSocket>]) {
    let now = inner.clock.now();
    let targets: Vec<SocketAddr> = {
        let mut shared = lock(&inner.shared);
        shared.peers.retain(|p| now - p.last_packet_arrival.max(p.first_seen) <= UdpReceiver::IDLE_PEER_TIMEOUT);
        match shared.last_packet_arrival {
            Some(last) if now - last < UdpReceiver::KEEPALIVE_ACTIVITY_WINDOW => {}
            _ => return,
        }
        shared
            .peers
            .iter()
            .filter(|p| now - p.last_packet_arrival < UdpReceiver::KEEPALIVE_ACTIVITY_WINDOW)
            .map(|p| p.address)
            .collect()
    };
    let payload = ReceiverKeepalive::encode(KeepaliveFlags(inner.keepalive_flags.load(Ordering::Relaxed)));
    for target in targets {
        if let Some(socket) = socket_for(sockets, target) {
            // Errors (unreachable sender) are not worth a log line per datagram.
            if socket.send_to(&payload, target).is_ok() {
                Counters::add(&inner.counters.keepalives_sent, 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_datagrams_and_keepalives_are_ignored() {
        assert!(is_ignored(&ReceiverKeepalive::encode(KeepaliveFlags::NONE)));
        let mut mic = vec![0x4D, 0x41, 0x42, 0x41, 5];
        mic.resize(30, 0);
        assert!(is_ignored(&mic));
        mic[4] = 6;
        assert!(!is_ignored(&mic));
    }
}
