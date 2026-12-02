//! The sender's audio socket: port of the Swift Mac sender's `UDPSender`
//! (Apps/Sender-macOS/Network/UDPSender.swift).
//!
//! Datagrams go to the current target address; the same socket receives
//! the receiver's 16-byte "MABK" keepalives (every 20 ms on the LAN profile)
//! and its mic datagrams, which count as keepalives too. Only datagrams from
//! the target address count. [`UdpSender::check_liveness`] feeds the
//! keepalive and send times into `ReceiverLiveness` (Swift: every 500 ms);
//! on `Reconnect` the owner resolves the receiver again and calls
//! [`UdpSender::set_target`], which starts a fresh "connection" even for the
//! same address.
//!
//! The sockets carry DSCP EF (46) like Network.framework's
//! `.interactiveVoice` service class, so Wi-Fi puts the stream in the WMM
//! voice queue; on Apple platforms `SO_NET_SERVICE_TYPE` is set to voice as
//! well.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use audio_io::Clock;
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::mic::MicDatagram;
use bridge_proto::selection::{LivenessDecision, LivenessState, ReceiverLiveness};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Unmaps an IPv4-mapped IPv6 address and keeps everything else as it is,
/// including the scope id of a link-local IPv6 address (`fe80::…%en0`),
/// without which a datagram to it cannot be sent.
pub fn canonical(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::from((v4, v6.port())),
            None => address,
        },
        SocketAddr::V4(_) => address,
    }
}

/// `ip` with `port`, keeping the scope id of `scope_from` when both are
/// IPv6 (the scope belongs to the interface, not the port).
pub fn with_port(scope_from: SocketAddr, port: u16) -> SocketAddr {
    match canonical(scope_from) {
        SocketAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(*v6.ip(), port, 0, v6.scope_id())),
        SocketAddr::V4(v4) => SocketAddr::from((*v4.ip(), port)),
    }
}

/// DSCP 46 (expedited forwarding) in the TOS byte.
const TOS_EXPEDITED_FORWARDING: u32 = 46 << 2;

/// The pipeline thread's copy of the target (see [`UdpSender::refresh`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetCache {
    generation: u64,
    target: Option<SocketAddr>,
}

impl TargetCache {
    pub fn target(&self) -> Option<SocketAddr> {
        self.target
    }
}

/// Point-in-time view of the link (Swift `LinkSnapshot`).
#[derive(Clone, Debug, PartialEq)]
pub struct LinkSnapshot {
    pub target: Option<SocketAddr>,
    pub link: Option<LivenessState>,
    /// Seconds since the last keepalive on the current connection.
    pub keepalive_age: Option<f64>,
    /// Connections recreated by the liveness check.
    pub reconnects: u64,
    pub peer_flags: KeepaliveFlags,
}

struct Link {
    target: Option<SocketAddr>,
    connection_start: f64,
    last_state: Option<LivenessState>,
    reconnects: u64,
}

struct Shared {
    clock: Arc<dyn Clock>,
    link: Mutex<Link>,
    /// Bumped (under the `link` lock) on every `set_target`, so the
    /// pipeline thread's [`TargetCache`] can notice a change without the
    /// lock.
    target_generation: AtomicU64,
    /// Clock seconds as f64 bits; NaN = none.
    last_keepalive: AtomicU64,
    unanswered_since: AtomicU64,
    peer_flags: AtomicU8,
    sent_datagrams: AtomicU64,
    sent_bytes: AtomicU64,
    send_errors: AtomicU64,
    keepalives: AtomicU64,
    mic_datagrams: AtomicU64,
    stop: AtomicBool,
}

const NONE: u64 = 0x7FF8_0000_0000_0001; // a NaN pattern

fn load_time(cell: &AtomicU64) -> Option<f64> {
    let value = f64::from_bits(cell.load(Ordering::Relaxed));
    (!value.is_nan()).then_some(value)
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct UdpSender {
    v4: UdpSocket,
    v6: Option<UdpSocket>,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

fn socket(address: SocketAddr) -> io::Result<UdpSocket> {
    let domain = if address.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
        // socket2 has no traffic-class setter on Windows or iOS.
        #[cfg(not(any(windows, target_os = "ios")))]
        let _ = socket.set_tclass_v6(TOS_EXPEDITED_FORWARDING);
    } else {
        let _ = socket.set_tos_v4(TOS_EXPEDITED_FORWARDING);
    }
    set_voice_service_type(&socket);
    let _ = socket.set_send_buffer_size(1 << 20);
    socket.bind(&SockAddr::from(address))?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(POLL_INTERVAL))?;
    Ok(socket)
}

/// `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO` (sys/socket.h), what
/// Network.framework's `.interactiveVoice` sets.
#[cfg(target_vendor = "apple")]
fn set_voice_service_type(socket: &Socket) {
    use std::os::fd::AsRawFd;
    const SO_NET_SERVICE_TYPE: i32 = 0x1116;
    const NET_SERVICE_TYPE_VO: i32 = 4; // sys/socket.h: Interactive Voice
    extern "C" {
        fn setsockopt(socket: i32, level: i32, name: i32, value: *const std::ffi::c_void, len: u32) -> i32;
    }
    const SOL_SOCKET: i32 = 0xffff;
    let value = NET_SERVICE_TYPE_VO;
    // SAFETY: a valid fd and a pointer to an i32 of the stated length.
    unsafe {
        setsockopt(
            socket.as_raw_fd(),
            SOL_SOCKET,
            SO_NET_SERVICE_TYPE,
            (&value as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

#[cfg(not(target_vendor = "apple"))]
fn set_voice_service_type(_socket: &Socket) {}

impl UdpSender {
    pub fn start(clock: Arc<dyn Clock>) -> io::Result<Self> {
        let v4 = socket(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
        let v6 = socket(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))).ok();
        let shared = Arc::new(Shared {
            clock,
            link: Mutex::new(Link { target: None, connection_start: 0.0, last_state: None, reconnects: 0 }),
            target_generation: AtomicU64::new(0),
            last_keepalive: AtomicU64::new(NONE),
            unanswered_since: AtomicU64::new(NONE),
            peer_flags: AtomicU8::new(0),
            sent_datagrams: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
            send_errors: AtomicU64::new(0),
            keepalives: AtomicU64::new(0),
            mic_datagrams: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let mut threads = Vec::new();
        for socket in std::iter::once(&v4).chain(v6.as_ref()) {
            let (socket, shared) = (socket.try_clone()?, Arc::clone(&shared));
            threads.push(
                std::thread::Builder::new().name("udp-sender-recv".into()).spawn(move || receive_loop(&socket, &shared))?,
            );
        }
        Ok(Self { v4, v6, shared, threads })
    }

    /// Local port of the IPv4 socket (tests).
    pub fn local_port_v4(&self) -> u16 {
        self.v4.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Points the sender at `target` and starts a fresh connection (also for
    /// the same address: that is how a liveness reconnect re-resolves).
    /// `None` stops sending.
    pub fn set_target(&self, target: Option<SocketAddr>) {
        let mut link = self.shared.lock();
        link.target = target.map(canonical);
        link.connection_start = self.shared.clock.now();
        link.last_state = target.map(|_| LivenessState::Connecting);
        self.shared.target_generation.fetch_add(1, Ordering::Release);
        self.shared.last_keepalive.store(NONE, Ordering::Relaxed);
        self.shared.unanswered_since.store(NONE, Ordering::Relaxed);
        // The flags describe the old peer's path (an expensive tailnet
        // path must not carry over to a LAN target).
        self.shared.peer_flags.store(KeepaliveFlags::NONE.0, Ordering::Relaxed);
    }

    pub fn target(&self) -> Option<SocketAddr> {
        self.shared.lock().target
    }

    /// Sends one datagram; dropped silently without a target.
    pub fn send(&self, datagram: &[u8]) {
        self.send_to(self.target(), datagram);
    }

    /// Brings `cache` up to date with the target without ever waiting: an
    /// atomic generation check, then a `try_lock` only when the target
    /// changed. If the lock is busy the cache keeps the old target and the
    /// next call tries again (a target change lands a tick later). For the
    /// pipeline thread, which must not block on a lock that a preempted
    /// control or receive thread holds.
    pub fn refresh(&self, cache: &mut TargetCache) {
        if self.shared.target_generation.load(Ordering::Acquire) == cache.generation {
            return;
        }
        let link = match self.shared.link.try_lock() {
            Ok(link) => link,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        cache.target = link.target;
        cache.generation = self.shared.target_generation.load(Ordering::Acquire);
    }

    /// Sends one datagram to the cached target (see [`Self::refresh`]).
    pub fn send_cached(&self, cache: &TargetCache, datagram: &[u8]) {
        self.send_to(cache.target, datagram);
    }

    fn send_to(&self, target: Option<SocketAddr>, datagram: &[u8]) {
        let Some(target) = target else { return };
        let socket = match target {
            SocketAddr::V4(_) => &self.v4,
            SocketAddr::V6(_) => match &self.v6 {
                Some(v6) => v6,
                None => return,
            },
        };
        if load_time(&self.shared.unanswered_since).is_none() {
            let _ = self.shared.unanswered_since.compare_exchange(
                NONE,
                self.shared.clock.now().to_bits(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        if socket.send_to(datagram, target).is_ok() {
            self.shared.sent_datagrams.fetch_add(1, Ordering::Relaxed);
            self.shared.sent_bytes.fetch_add(datagram.len() as u64, Ordering::Relaxed);
        } else {
            self.shared.send_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Datagrams the socket refused (no route, unscoped link-local, …)
    /// since the start.
    pub fn send_errors(&self) -> u64 {
        self.shared.send_errors.load(Ordering::Relaxed)
    }

    /// Datagrams and bytes sent since the last call (then reset).
    pub fn take_sent_counts(&self) -> (u64, u64) {
        (self.shared.sent_datagrams.swap(0, Ordering::Relaxed), self.shared.sent_bytes.swap(0, Ordering::Relaxed))
    }

    /// Keepalives and mic datagrams received from the target so far.
    pub fn received_counts(&self) -> (u64, u64) {
        (self.shared.keepalives.load(Ordering::Relaxed), self.shared.mic_datagrams.load(Ordering::Relaxed))
    }

    /// Swift `checkLiveness`: returns the decision; on `Reconnect` the
    /// caller resolves again and calls [`Self::set_target`].
    pub fn check_liveness(&self, timeout: f64) -> LivenessDecision {
        let now = self.shared.clock.now();
        let keepalive = load_time(&self.shared.last_keepalive);
        let unanswered = load_time(&self.shared.unanswered_since);
        let mut link = self.shared.lock();
        if link.target.is_none() {
            return LivenessDecision::Keep;
        }
        let (state, decision) = ReceiverLiveness::assess_with_timeout(
            (now - link.connection_start).max(0.0),
            true,
            keepalive.map(|k| (now - k).max(0.0)),
            unanswered.map(|u| (now - u).max(0.0)),
            timeout,
        );
        if decision == LivenessDecision::Reconnect {
            link.reconnects += 1;
            link.last_state = Some(LivenessState::NoResponse);
        } else if !(state == LivenessState::Connecting && link.last_state == Some(LivenessState::NoResponse)) {
            // After a timeout keep reporting "no response" until a
            // keepalive arrives on the new connection.
            link.last_state = Some(state);
        }
        decision
    }

    pub fn snapshot(&self) -> LinkSnapshot {
        let now = self.shared.clock.now();
        let link = self.shared.lock();
        LinkSnapshot {
            target: link.target,
            link: link.target.and(link.last_state),
            keepalive_age: link.target.and(load_time(&self.shared.last_keepalive)).map(|k| (now - k).max(0.0)),
            reconnects: link.reconnects,
            peer_flags: KeepaliveFlags(self.shared.peer_flags.load(Ordering::Relaxed)),
        }
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for UdpSender {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Runs user-interactive like Swift's `UDPSender` queue. It takes the link
/// lock for every datagram; the pipeline thread only ever `try_lock`s it
/// ([`UdpSender::refresh`]), so a preempted receive thread cannot stall it.
fn receive_loop(socket: &UdpSocket, shared: &Shared) {
    crate::thread_qos::raise_to_user_interactive();
    let mut buffer = [0u8; 2048];
    while !shared.stop.load(Ordering::SeqCst) {
        let (length, from) = match socket.recv_from(&mut buffer) {
            Ok(received) => received,
            Err(_) => continue,
        };
        let from = canonical(from);
        // Held while recording, so a datagram from the old target cannot
        // land after `set_target` reset the link state.
        let link = shared.lock();
        if link.target.map(|t| (t.ip(), t.port())) != Some((from.ip(), from.port())) {
            continue;
        }
        let data = &buffer[..length];
        let now = shared.clock.now().to_bits();
        if let Some(flags) = ReceiverKeepalive::decode(data) {
            shared.last_keepalive.store(now, Ordering::Relaxed);
            shared.unanswered_since.store(NONE, Ordering::Relaxed);
            shared.peer_flags.store(flags.0, Ordering::Relaxed);
            shared.keepalives.fetch_add(1, Ordering::Relaxed);
        } else if MicDatagram::is_mic_datagram(data) {
            // The phone is alive too. TODO(M3): play the phone's microphone.
            shared.last_keepalive.store(now, Ordering::Relaxed);
            shared.unanswered_since.store(NONE, Ordering::Relaxed);
            shared.mic_datagrams.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{canonical, with_port, TargetCache, UdpSender};
    use audio_io::SystemClock;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
    use std::sync::Arc;

    #[test]
    fn the_target_cache_follows_set_target_and_never_waits_for_the_lock() {
        let sender = UdpSender::start(Arc::new(SystemClock::new())).unwrap();
        let mut cache = TargetCache::default();
        sender.refresh(&mut cache);
        assert_eq!(cache.target(), None);
        let first = SocketAddr::from((Ipv4Addr::LOCALHOST, 40_001));
        sender.set_target(Some(first));
        sender.refresh(&mut cache);
        assert_eq!(cache.target(), Some(first));
        // Another thread holds the link lock (a preempted holder): the
        // refresh returns at once with the old target, then catches up.
        let second = SocketAddr::from((Ipv4Addr::LOCALHOST, 40_002));
        sender.set_target(Some(second));
        let held = sender.shared.lock();
        let started = std::time::Instant::now();
        sender.refresh(&mut cache);
        assert!(started.elapsed() < std::time::Duration::from_millis(50));
        assert_eq!(cache.target(), Some(first));
        drop(held);
        sender.refresh(&mut cache);
        assert_eq!(cache.target(), Some(second));
        sender.set_target(None);
        sender.refresh(&mut cache);
        assert_eq!(cache.target(), None);
    }

    /// The expensive-path flag belongs to the peer that sent it: a new
    /// target (or a failover back to the LAN) starts without it, and a late
    /// keepalive from the old target cannot bring it back.
    #[test]
    fn peer_flags_do_not_carry_over_to_a_new_target() {
        use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
        use std::net::UdpSocket;
        use std::time::{Duration, Instant};

        let sender = UdpSender::start(Arc::new(SystemClock::new())).unwrap();
        let to_sender = SocketAddr::from((Ipv4Addr::LOCALHOST, sender.local_port_v4()));
        let old_peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let new_peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let wait_for_keepalives = |count: u64| {
            let start = Instant::now();
            while sender.received_counts().0 < count {
                assert!(start.elapsed() < Duration::from_secs(10), "keepalive {count} not received");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        sender.set_target(Some(old_peer.local_addr().unwrap()));
        old_peer.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::EXPENSIVE_PATH), to_sender).unwrap();
        wait_for_keepalives(1);
        assert!(sender.snapshot().peer_flags.contains(KeepaliveFlags::EXPENSIVE_PATH));

        sender.set_target(Some(new_peer.local_addr().unwrap()));
        assert!(sender.snapshot().peer_flags.is_empty(), "cleared with the target");
        old_peer.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::EXPENSIVE_PATH), to_sender).unwrap();
        new_peer.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::NONE), to_sender).unwrap();
        wait_for_keepalives(2);
        // Give a stray datagram from the old peer time to (wrongly) land.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(sender.received_counts().0, 2, "the old peer is ignored");
        assert!(sender.snapshot().peer_flags.is_empty());
    }

    #[test]
    fn link_local_scope_survives_and_mapped_v4_is_unmapped() {
        let scoped = SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 50_000, 0, 7));
        assert_eq!(canonical(scoped), scoped);
        let moved = with_port(scoped, 49_000);
        assert_eq!(moved, SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 49_000, 0, 7)));
        let mapped = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 2).to_ipv6_mapped(), 1234));
        assert_eq!(canonical(mapped), SocketAddr::from((Ipv4Addr::new(192, 168, 1, 2), 1234)));
        assert_eq!(with_port(mapped, 49_000), SocketAddr::from((Ipv4Addr::new(192, 168, 1, 2), 49_000)));
        let plain = SocketAddr::from((Ipv6Addr::LOCALHOST, 9));
        assert_eq!(canonical(plain), plain);
    }
}
