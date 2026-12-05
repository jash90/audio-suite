//! The client half of `peer-link`: what a phone needs to talk to one Mac
//! (`docs/phone-handoff.md`, section 10). A [`Client`] keeps the link to
//! the paired Mac up on a thread of its own: it dials and redials
//! ([`Supervisor`]), answers the Mac's `Ping` and `DeviceWhere`, sends the
//! phone's requests one at a time with a fresh request id each, and
//! delivers the Mac's `Devices` and `DeviceEvent` to a
//! [`ClientListener`].
//!
//! Where to reach the Mac comes from the caller ([`Client::set_addresses`]):
//! on iOS the app browses with `NWBrowser`, since the crate's own browser
//! would need the multicast entitlement there.
//!
//! iOS suspends an app in the background, and the Mac closes a link that
//! stays silent for 15 s. When the app returns it calls
//! [`Client::wake`]: the client probes the link and drops it when the Mac
//! does not answer, and dials again.

use std::collections::VecDeque;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use super::link::Link;
use super::transport::Transport;
use super::{BoxedEntropy, EntropyFactory};
use crate::connection::LocalPeer;
use crate::device::{DeviceEntry, DeviceId};
use crate::message::PHONE_HANDOFF_VERSION;
use crate::pairing::OneTimeCode;
use crate::supervisor::{Adopt, Decision, LinkStatus, ReconnectPolicy, SessionKey, Supervisor};
use crate::{DeviceEvent, Error, HandoffId, KeyStore, Message, Mode, PeerId, PeerRecord, Reason};

/// The handshake must finish within this.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Requests that may wait for their turn or for a session; a call beyond
/// that fails with [`ClientError::Busy`] at once.
pub const MAX_QUEUED: usize = 8;

/// What a client runs with.
#[derive(Clone)]
pub struct ClientConfig {
    pub store: Arc<dyn KeyStore>,
    pub local: LocalPeer,
    pub entropy: EntropyFactory,
    pub policy: ReconnectPolicy,
    /// How long a request waits for a session to the Mac before it fails
    /// with [`ClientError::NotConnected`].
    pub connect_wait_ms: u64,
    /// How long the Mac gets for the first answer to a request it was
    /// sent; then the request is reported
    /// [`ClientEvent::Unanswered`] (its events may still come).
    pub answer_wait_ms: u64,
    /// How long the link gets to answer the probe of [`Client::wake`].
    pub probe_wait_ms: u64,
    /// Turn length of the loop (tests use a short one).
    pub tick_ms: u64,
    /// How long a call waits for its answer before it takes its request
    /// back ([`ClientError::TimedOut`]): long enough for a session to come
    /// up and for the requests ahead of it to be answered or time out.
    pub patience_ms: u64,
}

impl ClientConfig {
    /// Defaults for everything but the dependencies. Nobody dials a phone,
    /// so it never waits for the other side's dial.
    pub fn new(store: Arc<dyn KeyStore>, local: LocalPeer, entropy: EntropyFactory) -> Self {
        Self {
            store,
            local,
            entropy,
            policy: ReconnectPolicy { higher_id_grace_ms: 0, ..ReconnectPolicy::default() },
            connect_wait_ms: 8_000,
            answer_wait_ms: 20_000,
            probe_wait_ms: 2_000,
            tick_ms: 50,
            patience_ms: 8_000 + 2 * 20_000 + 5_000,
        }
    }
}

/// How the link to the Mac is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// No Mac is paired with this phone.
    NotPaired,
    /// The paired Mac has no known address: it was not found on the
    /// network, so there is nothing to dial.
    NotFound,
    /// Reaching the Mac: dialing, or waiting to dial again.
    Connecting,
    /// A session is up. `version` is the protocol version negotiated: below
    /// [`PHONE_HANDOFF_VERSION`] the Mac cannot list, release or connect
    /// devices.
    Online { version: u8 },
    /// The Mac refused the session: it no longer knows this phone.
    Forgotten,
}

/// A request of this phone, as events name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    List,
    Release { id: HandoffId, device: DeviceId },
    TakeBack { id: HandoffId, device: DeviceId },
}

/// What the client tells the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEvent {
    /// The link to the Mac changed.
    State(ConnectionState),
    /// The Mac's answer to a list: its paired devices by opaque id.
    /// `problem` is set when it could not read them (then `devices` is
    /// empty).
    Devices { problem: Option<Reason>, devices: Vec<DeviceEntry> },
    /// What happened to a request on the Mac.
    DeviceEvent { id: HandoffId, device: DeviceId, event: DeviceEvent, reason: Option<Reason> },
    /// The Mac did not answer the request in time, or the link went down
    /// before its answer. The request may still run there: its events, if
    /// any, follow.
    Unanswered(Request),
}

/// Implemented by the app.
///
/// Called on the client's own thread, never while the client holds a lock
/// one of its methods takes. The blocking methods of [`Client`] must not be
/// called from here (they would wait for their own turn and fail).
pub trait ClientListener: Send + Sync {
    fn on_event(&self, event: ClientEvent);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The client was stopped.
    Stopped,
    /// Called from the listener: that would wait for itself.
    OnEventThread,
    /// No Mac is paired with this phone.
    NotPaired,
    /// No session to the Mac came up in time.
    NotConnected,
    /// The call waited longer than [`ClientConfig::patience_ms`] for the
    /// requests ahead of it: this one was taken back and not sent.
    TimedOut,
    /// The session speaks a protocol version without the phone handoff.
    NeedsUpdate { version: u8 },
    /// Too many requests wait already ([`MAX_QUEUED`]).
    Busy,
    /// The pairing code is not six digits.
    BadCodeText,
    /// The Mac, or the protocol, refused: the wrong code, no pairing
    /// window, a version mismatch, a Mac that forgot this phone.
    Refused(Reason),
    /// The Mac could not be reached, or the link failed.
    Unreachable(String),
    /// The key store failed.
    Store(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Stopped => f.write_str("the client was stopped"),
            ClientError::OnEventThread => f.write_str("called from the event callback"),
            ClientError::NotPaired => f.write_str("no Mac is paired with this phone"),
            ClientError::NotConnected => f.write_str("the Mac is not reachable"),
            ClientError::TimedOut => f.write_str("the request was not sent in time: the Mac is slow to answer"),
            ClientError::NeedsUpdate { version } => {
                write!(f, "the Mac speaks protocol version {version}; version {PHONE_HANDOFF_VERSION} is needed for the phone handoff")
            }
            ClientError::Busy => f.write_str("too many requests at once"),
            ClientError::BadCodeText => f.write_str("the code is six digits"),
            ClientError::Refused(reason) => write!(f, "the Mac refused: {reason}"),
            ClientError::Unreachable(reason) => write!(f, "{reason}"),
            ClientError::Store(reason) => write!(f, "key store: {reason}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Everything the UI shows, read in one go (the events give the same over
/// time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSnapshot {
    pub link: ConnectionState,
    /// The paired Mac, if any.
    pub mac: Option<PeerRecord>,
    /// The last list the Mac sent (empty before the first).
    pub devices: Vec<DeviceEntry>,
    /// Why the Mac could not read its devices, as it said.
    pub devices_problem: Option<Reason>,
    /// The last error of a dial or a session (for logs and details).
    pub last_error: Option<String>,
}

/// The phone's link to one Mac. Create it with [`Client::start`], end it
/// with [`Client::shutdown`]. Clones share one client; dropping them ends
/// nothing.
///
/// The requests block until they were sent (and return the request id) or
/// failed; the Mac's answers arrive as events. A session replaces an older
/// one, and a pairing replaces the Mac that was paired before.
///
/// The client keeps the listener until its thread ends (`shutdown`), so a
/// listener that holds the client forms a cycle that `shutdown` breaks.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

enum Command {
    Addresses(Vec<SocketAddr>),
    Request(Queued),
    /// The pairing connection, to keep as the first session.
    Paired {
        record: PeerRecord,
        addresses: Vec<SocketAddr>,
        link: Link,
        reply: Sender<Result<(), ClientError>>,
    },
    /// A session over a transport the caller already connected (tests).
    Session {
        peer: PeerRecord,
        link: Link,
        reply: Sender<Result<(), ClientError>>,
    },
    /// The result of a dial: the session, or the error (the structured
    /// form the link closed with, if any, and the id the other side sent in
    /// its `Hello`, if it did). `session_at_start` is the session that
    /// existed when the dial began ([`dial_is_stale`]).
    Dialed {
        expected: PeerId,
        outcome: Result<(PeerRecord, Link), DialFailure>,
        session_at_start: Option<u64>,
    },
    Forget {
        reply: Sender<Result<(), ClientError>>,
    },
    /// A call gave up waiting: take its item out of the queue. Answered
    /// false when the item is gone already (it was sent, or refused).
    Cancel {
        token: u64,
        reply: Sender<bool>,
    },
    Wake,
}

/// What kind of request a queued item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    List,
    Release {
        id: HandoffId,
        device: DeviceId,
    },
    TakeBack {
        id: HandoffId,
        device: DeviceId,
    },
    /// The outcome of a release on this phone: it has the device, or the
    /// user gave up. Not a new request: it names the release's id.
    Report {
        id: HandoffId,
        device: DeviceId,
        got: bool,
    },
}

impl Kind {
    fn message(self) -> Message {
        match self {
            Kind::List => Message::DeviceList,
            Kind::Release { id, device } => Message::ReleaseToMe { id, device },
            Kind::TakeBack { id, device } => Message::ConnectThere { id, device },
            Kind::Report { id, device, got } => Message::ReleaseReport { id, device, got },
        }
    }

    /// The request this item is, once sent (`None` for a report).
    fn request(self) -> Option<Request> {
        match self {
            Kind::List => Some(Request::List),
            Kind::Release { id, device } => Some(Request::Release { id, device }),
            Kind::TakeBack { id, device } => Some(Request::TakeBack { id, device }),
            Kind::Report { .. } => None,
        }
    }

    fn id(self) -> Option<HandoffId> {
        match self {
            Kind::Release { id, .. } | Kind::TakeBack { id, .. } => Some(id),
            _ => None,
        }
    }
}

/// Why a dial failed.
struct DialFailure {
    /// What happened, as text.
    reason: String,
    /// The error the link closed with, if the peer or the protocol ended it.
    error: Option<Error>,
    /// The id the other side sent in its `Hello`, if it did.
    answered: Option<PeerId>,
}

struct Queued {
    /// Identifies the item to the call that waits for it.
    token: u64,
    kind: Kind,
    reply: Sender<Result<Option<HandoffId>, ClientError>>,
    /// How long the item may wait for a session.
    deadline: Instant,
}

struct Session {
    serial: u64,
    link: Link,
    version: u8,
}

#[derive(Clone)]
struct Shared {
    link: ConnectionState,
    mac: Option<PeerRecord>,
    devices: Vec<DeviceEntry>,
    devices_problem: Option<Reason>,
    last_error: Option<String>,
}

struct Inner {
    cfg: ClientConfig,
    started: Instant,
    stop: AtomicBool,
    /// The worker's inbox; `None` once the worker ended.
    tx: Mutex<Option<Sender<Command>>>,
    worker_id: OnceLock<ThreadId>,
    /// Numbers the queued items, so a call can take its own back.
    next_token: AtomicU64,
    listener: Mutex<Option<Arc<dyn ClientListener>>>,
    shared: Mutex<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn lock_shared(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// A sender for the worker's inbox (`None` once the worker ended).
    fn send_channel(&self) -> Option<Sender<Command>> {
        lock(&self.tx).clone()
    }

    /// Puts `command` in the worker's inbox.
    fn send(&self, command: Command) -> Result<(), ClientError> {
        self.send_channel().ok_or(ClientError::Stopped)?.send(command).map_err(|_| ClientError::Stopped)
    }

    fn snapshot(&self) -> ClientSnapshot {
        let shared = self.lock_shared();
        ClientSnapshot {
            link: shared.link,
            mac: shared.mac.clone(),
            devices: shared.devices.clone(),
            devices_problem: shared.devices_problem,
            last_error: shared.last_error.clone(),
        }
    }
}

/// The worker's state, all on its own thread.
struct Worker {
    /// The paired Mac; `None` until the first pairing.
    mac: Option<PeerRecord>,
    /// The link policy for `mac`.
    sup: Option<Supervisor>,
    /// The Mac refused a session with `NotPaired`: it forgot this phone.
    forgotten: bool,
    /// The addresses the caller last gave.
    addresses: Vec<SocketAddr>,
    /// Where the Mac refused this phone (while `forgotten`): it is asked
    /// again only when discovery finds it at other addresses.
    forgotten_at: Vec<SocketAddr>,
    session: Option<Session>,
    next_serial: u64,
    /// Requests waiting to be sent, oldest first.
    queue: VecDeque<Queued>,
    /// The request that was sent and waits for the Mac's first answer. At
    /// most one, so that the Mac's queue is never filled from here.
    awaiting: Option<(Request, Instant)>,
    /// The probe of a `Wake` that was not answered yet.
    probe: Option<Instant>,
    last_error: Option<String>,
}

impl Worker {
    fn new(mac: Option<PeerRecord>, local: PeerId, policy: ReconnectPolicy) -> Self {
        // A Mac from the key store is supervised from the start; nothing
        // is dialed until its address is known.
        let sup = mac.as_ref().map(|mac| Supervisor::new(local, mac.id, policy));
        Worker {
            mac,
            sup,
            forgotten: false,
            addresses: Vec::new(),
            forgotten_at: Vec::new(),
            session: None,
            next_serial: 1,
            queue: VecDeque::new(),
            awaiting: None,
            probe: None,
            last_error: None,
        }
    }

    fn state(&self) -> ConnectionState {
        if self.forgotten {
            return ConnectionState::Forgotten;
        }
        let Some(sup) = &self.sup else {
            return ConnectionState::NotPaired;
        };
        match sup.status() {
            LinkStatus::Offline => ConnectionState::NotFound,
            LinkStatus::Waiting { .. } | LinkStatus::Connecting => ConnectionState::Connecting,
            LinkStatus::Online => ConnectionState::Online { version: self.session.as_ref().map_or(0, |s| s.version) },
        }
    }

    /// Keeps `snapshot` in step and reports a new link state.
    fn sync_state(&mut self, inner: &Arc<Inner>) {
        let state = self.state();
        let changed = {
            let mut shared = inner.lock_shared();
            let changed = shared.link != state;
            shared.link = state;
            shared.last_error = self.last_error.clone();
            changed
        };
        if changed {
            emit(inner, ClientEvent::State(state));
        }
    }

    fn note_error(&mut self, error: String) {
        self.last_error = Some(error);
    }

    /// A new Mac is paired: it replaces whatever was there.
    fn set_mac(&mut self, inner: &Arc<Inner>, mac: PeerRecord) {
        self.mac = Some(mac.clone());
        self.sup = Some(Supervisor::new(inner.cfg.local.id, mac.id, inner.cfg.policy));
        self.forgotten = false;
        self.last_error = None;
        let mut shared = inner.lock_shared();
        shared.mac = Some(mac);
        shared.devices = Vec::new();
        shared.devices_problem = None;
    }
}

fn emit(inner: &Arc<Inner>, event: ClientEvent) {
    let listener = lock(&inner.listener).clone();
    if let Some(listener) = listener {
        listener.on_event(event);
    }
}

/// Why a link ended: the structured error when the peer or the protocol
/// ended it, else the text of the failure.
fn link_error(link: &Link, text: String) -> ClientError {
    match link.close_error() {
        Some(Error::Aborted(reason)) | Some(Error::Refused(reason)) => ClientError::Refused(*reason),
        Some(Error::BadCode) => ClientError::Refused(Reason::BadCode),
        _ => ClientError::Unreachable(text),
    }
}

/// Connects and runs the handshake on the caller's thread.
fn dial_link(
    local: &LocalPeer,
    mode: Mode,
    entropy: BoxedEntropy,
    addresses: &[SocketAddr],
) -> Result<(PeerRecord, bool, Link), ClientError> {
    if addresses.is_empty() {
        return Err(ClientError::Unreachable("no address of the Mac is known".into()));
    }
    let mut link = Link::connect(addresses, local.clone(), mode, entropy).map_err(ClientError::Unreachable)?;
    match link.establish(HANDSHAKE) {
        Ok((peer, paired)) => Ok((peer, paired, link)),
        Err(e) => Err(link_error(&link, e)),
    }
}

/// Whether a dial that just finished is stale: a session came up after the
/// dial began (a pairing, a session the caller connected), and that one is
/// the newer.
fn dial_is_stale(session_at_start: Option<u64>, session_now: Option<u64>) -> bool {
    session_now.is_some() && session_now != session_at_start
}

/// Whether two address lists name the same addresses, in any order.
fn same_addresses(a: &[SocketAddr], b: &[SocketAddr]) -> bool {
    let sorted = |list: &[SocketAddr]| {
        let mut list = list.to_vec();
        list.sort();
        list.dedup();
        list
    };
    sorted(a) == sorted(b)
}

/// Whether the Mac forgot this phone: it said who it is (its `Hello`
/// carries its id, as the Bonjour record does) and the session did not
/// come up. A stranger at the same address refuses too, but of its own
/// id: that is "not reachable", not "forgotten".
///
/// A Mac that refuses sends its `Abort` and closes at once, so the
/// `Abort` can be lost in the close: the phone's next send fails, it reads
/// the end of the stream, or (on Windows) the reset the close turns into
/// when data of ours was still unread. From our own Mac, right after its
/// `Hello`, each means the same. Only a handshake that timed out does
/// not: that Mac may just be slow.
fn is_forgotten(failure: &DialFailure, mac: PeerId) -> bool {
    if failure.answered != Some(mac) {
        return false;
    }
    match &failure.error {
        Some(Error::Aborted(Reason::NotPaired)) => true,
        None => failure.reason != "handshake timed out",
        _ => false,
    }
}

impl Client {
    /// Starts the client thread and loads the paired Mac from the key
    /// store. Nothing is dialed until [`Client::set_addresses`] says where
    /// the Mac is.
    pub fn start(cfg: ClientConfig, listener: Option<Arc<dyn ClientListener>>) -> Result<Client, String> {
        let peers = cfg.store.peers().map_err(|e| e.to_string())?;
        // One Mac per phone. Should a store hold more than one record, the
        // first by name is the Mac; the others stay stored, unused.
        let mac = peers.into_iter().min_by_key(|p| p.name.clone());
        let shared = Shared {
            link: if mac.is_some() { ConnectionState::NotFound } else { ConnectionState::NotPaired },
            mac: mac.clone(),
            devices: Vec::new(),
            devices_problem: None,
            last_error: None,
        };
        let (tx, rx) = channel();
        let worker = Worker::new(mac, cfg.local.id, cfg.policy);
        let inner = Arc::new(Inner {
            cfg,
            started: Instant::now(),
            stop: AtomicBool::new(false),
            tx: Mutex::new(Some(tx)),
            worker_id: OnceLock::new(),
            next_token: AtomicU64::new(1),
            listener: Mutex::new(listener),
            shared: Mutex::new(shared),
        });
        let spawned = {
            let inner = Arc::clone(&inner);
            thread::Builder::new().name("peer-link client".into()).spawn(move || run(inner, worker, rx))
        };
        match spawned {
            Ok(worker) => Ok(Client { inner, worker: Arc::new(Mutex::new(Some(worker))) }),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The paired Mac, if any.
    pub fn mac(&self) -> Option<PeerRecord> {
        self.inner.lock_shared().mac.clone()
    }

    /// Everything the UI shows, as it is now.
    pub fn snapshot(&self) -> ClientSnapshot {
        self.inner.snapshot()
    }

    /// Where the Mac can be dialed now (from discovery); empty when it is
    /// not on the network. The client dials the first address that
    /// answers.
    pub fn set_addresses(&self, addresses: Vec<SocketAddr>) {
        let _ = self.inner.send(Command::Addresses(addresses));
    }

    /// Pairs with the Mac that shows `code`, at one of `addresses` (blocks
    /// for the handshake). A Mac paired before is forgotten here and its
    /// session closed: a phone has one Mac. The pairing connection stays
    /// as the first session, and `addresses` are where it is redialed.
    pub fn pair(&self, addresses: &[SocketAddr], code: &str) -> Result<PeerRecord, ClientError> {
        let inner = &self.inner;
        if inner.stopping() {
            return Err(ClientError::Stopped);
        }
        if self.on_worker() {
            return Err(ClientError::OnEventThread);
        }
        let code = OneTimeCode::parse(code).map_err(|_| ClientError::BadCodeText)?;
        let (peer, paired, link) =
            dial_link(&inner.cfg.local, Mode::PairInitiator { code }, (inner.cfg.entropy)(), addresses)?;
        if !paired {
            return Err(ClientError::Refused(Reason::NotPairing));
        }
        // Saved before the link is handed over: the worker starts from the
        // store's view.
        if let Some(old) = inner.lock_shared().mac.clone().filter(|old| old.id != peer.id) {
            inner.cfg.store.remove_peer(old.id).map_err(|e| ClientError::Store(e.to_string()))?;
        }
        inner.cfg.store.put_peer(&peer).map_err(|e| ClientError::Store(e.to_string()))?;
        let (reply, done) = channel();
        inner.send(Command::Paired { record: peer.clone(), addresses: addresses.to_vec(), link, reply })?;
        done.recv_timeout(HANDSHAKE).map_err(|_| ClientError::Stopped)??;
        Ok(peer)
    }

    /// Removes the paired Mac (its key is deleted; the Mac keeps its
    /// record until it forgets this phone too) and closes the session.
    pub fn forget(&self) -> Result<(), ClientError> {
        let inner = &self.inner;
        if inner.stopping() {
            return Err(ClientError::Stopped);
        }
        if self.on_worker() {
            return Err(ClientError::OnEventThread);
        }
        let (reply, done) = channel();
        inner.send(Command::Forget { reply })?;
        done.recv_timeout(HANDSHAKE).map_err(|_| ClientError::Stopped)?
    }

    /// Asks for the Mac's devices; the answer is
    /// [`ClientEvent::Devices`].
    pub fn list_devices(&self) -> Result<(), ClientError> {
        self.request(Kind::List).map(|_| ())
    }

    /// Asks the Mac to let `device` go (it keeps it away for a while).
    /// Returns the request's id; what happens is told by
    /// [`ClientEvent::DeviceEvent`] for it.
    pub fn release(&self, device: DeviceId) -> Result<HandoffId, ClientError> {
        let id = self.fresh_id()?;
        self.request(Kind::Release { id, device })?.ok_or(ClientError::Stopped)
    }

    /// How a release ended on this phone: `got` is true when the device
    /// is here, false when the user gave up (the Mac connects it again).
    pub fn report(&self, id: HandoffId, device: DeviceId, got: bool) -> Result<(), ClientError> {
        self.request(Kind::Report { id, device, got }).map(|_| ())
    }

    /// Asks the Mac to connect `device` there. Returns the request's id;
    /// the answer is a [`ClientEvent::DeviceEvent`].
    pub fn take_back(&self, device: DeviceId) -> Result<HandoffId, ClientError> {
        let id = self.fresh_id()?;
        self.request(Kind::TakeBack { id, device })?.ok_or(ClientError::Stopped)
    }

    /// The app came back from the background: a link that looks fine may
    /// have been closed meanwhile (the Mac drops a silent one after 15 s).
    /// The link is probed and dropped when the Mac does not answer; without
    /// a link, the next dial is due now.
    pub fn wake(&self) {
        let _ = self.inner.send(Command::Wake);
    }

    /// Ends the thread: closes the session (requests in it fail) and
    /// joins. Idempotent; the requests of a stopped client fail with
    /// [`ClientError::Stopped`].
    pub fn shutdown(&self) {
        if self.inner.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        let worker = lock(&self.worker).take();
        if let Some(worker) = worker {
            if !self.on_worker() {
                let _ = worker.join();
            }
        }
    }

    /// Opens a session to the paired Mac over an already connected
    /// transport (in-memory tests; the supervisor dials TCP itself).
    pub fn connect_over(&self, transport: Box<dyn Transport>) -> Result<(), ClientError> {
        let inner = &self.inner;
        if inner.stopping() {
            return Err(ClientError::Stopped);
        }
        let record = inner.lock_shared().mac.clone().ok_or(ClientError::NotPaired)?;
        let mut link = Link::start(
            transport,
            inner.cfg.local.clone(),
            Mode::SessionInitiator { expected: record.clone() },
            (inner.cfg.entropy)(),
        )
        .map_err(ClientError::Unreachable)?;
        let (peer, _) = link.establish(HANDSHAKE).map_err(|e| link_error(&link, e))?;
        let (reply, done) = channel();
        inner.send(Command::Session { peer, link, reply })?;
        done.recv_timeout(HANDSHAKE).map_err(|_| ClientError::Stopped)?
    }

    fn fresh_id(&self) -> Result<HandoffId, ClientError> {
        if self.inner.stopping() {
            return Err(ClientError::Stopped);
        }
        let mut raw = [0u8; 16];
        (self.inner.cfg.entropy)().fill(&mut raw);
        Ok(HandoffId(raw))
    }

    /// Puts a request in the queue and waits until it was sent (`Ok`, with
    /// the id it was sent under) or refused. Sent means: written to an
    /// authenticated session; the answer comes as an event.
    fn request(&self, kind: Kind) -> Result<Option<HandoffId>, ClientError> {
        let inner = &self.inner;
        if inner.stopping() {
            return Err(ClientError::Stopped);
        }
        if self.on_worker() {
            return Err(ClientError::OnEventThread);
        }
        {
            let shared = inner.lock_shared();
            match shared.link {
                ConnectionState::NotPaired => return Err(ClientError::NotPaired),
                ConnectionState::Forgotten => return Err(ClientError::Refused(Reason::NotPaired)),
                ConnectionState::Online { version } if version < PHONE_HANDOFF_VERSION => {
                    return Err(ClientError::NeedsUpdate { version })
                }
                _ => {}
            }
        }
        let wait = Duration::from_millis(inner.cfg.connect_wait_ms);
        let (reply, done) = channel();
        let token = inner.next_token.fetch_add(1, Ordering::Relaxed);
        inner.send(Command::Request(Queued { token, kind, reply, deadline: Instant::now() + wait }))?;
        // The worker answers every item: when sent, or at the latest when
        // its wait for a session is over. An item that waits for its turn
        // behind other requests is the worker's to order; should they take
        // longer than the patience, the call takes its item back rather
        // than report a failure for a request that may still go out.
        let patience = Duration::from_millis(inner.cfg.patience_ms.max(inner.cfg.connect_wait_ms + 1_000));
        match done.recv_timeout(patience) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                let (reply, cancelled) = channel();
                inner.send(Command::Cancel { token, reply })?;
                match cancelled.recv_timeout(Duration::from_secs(5)) {
                    // Still queued: out it goes, and nothing is sent.
                    Ok(true) => Err(ClientError::TimedOut),
                    // It left the queue just before: its answer is already
                    // on the way.
                    Ok(false) => done.recv_timeout(Duration::from_secs(5)).map_err(|_| ClientError::Stopped)?,
                    Err(_) => Err(ClientError::Stopped),
                }
            }
            Err(RecvTimeoutError::Disconnected) => Err(ClientError::Stopped),
        }
    }

    fn on_worker(&self) -> bool {
        self.inner.worker_id.get() == Some(&thread::current().id())
    }
}

/// The client thread.
fn run(inner: Arc<Inner>, mut worker: Worker, rx: Receiver<Command>) {
    let _ = inner.worker_id.set(thread::current().id());
    let tick = Duration::from_millis(inner.cfg.tick_ms.clamp(5, 200));
    emit(&inner, ClientEvent::State(worker.state()));
    while !inner.stopping() {
        drain(&inner, &mut worker, &rx);
        if inner.stopping() {
            break;
        }
        worker.supervise(&inner);
        worker.read(&inner, tick);
        // What came in while the link was read goes out in this turn.
        drain(&inner, &mut worker, &rx);
        if inner.stopping() {
            break;
        }
        worker.deadlines(&inner);
        worker.flush(&inner);
        worker.sync_state(&inner);
        if worker.session.is_none() {
            thread::sleep(tick);
        }
    }
    // Closed for new commands first, so a call that arrives now fails at
    // once; what was queued is still answered.
    *lock(&inner.tx) = None;
    drain(&inner, &mut worker, &rx);
    worker.finish();
    // The thread is over: let go of the listener, so one that holds the
    // client does not keep it alive.
    *lock(&inner.listener) = None;
}

fn drain(inner: &Arc<Inner>, worker: &mut Worker, rx: &Receiver<Command>) {
    loop {
        match rx.try_recv() {
            Ok(command) => worker.command(inner, command),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                inner.stop.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

impl Worker {
    fn command(&mut self, inner: &Arc<Inner>, command: Command) {
        match command {
            Command::Addresses(addresses) => {
                let now = inner.now_ms();
                let mut changed = addresses != self.addresses;
                self.addresses = addresses.clone();
                if self.forgotten {
                    // Nothing to dial until the phone is paired again, or
                    // the Mac shows up somewhere else: then it is asked
                    // once more (a link that broke during the handshake
                    // looked like a refusal). The same addresses gone and
                    // back are not somewhere else.
                    if addresses.is_empty() || same_addresses(&addresses, &self.forgotten_at) {
                        return;
                    }
                    self.forgotten = false;
                    changed = true;
                }
                if let Some(sup) = self.sup.as_mut() {
                    sup.set_addresses(addresses, now);
                    // The Mac is seen and there is no link: do not sit out
                    // the backoff (the addresses may be the same as before
                    // the app was suspended).
                    if changed && self.session.is_none() && !self.addresses.is_empty() {
                        sup.request_now(now);
                    }
                }
            }
            Command::Request(item) => {
                // A list is the same question however often it is asked:
                // while one waits for its answer, another is answered with
                // that one's.
                let list_waiting = self.awaiting.as_ref().is_some_and(|(r, _)| *r == Request::List)
                    || self.queue.iter().any(|q| q.kind == Kind::List);
                if item.kind == Kind::List && list_waiting {
                    let _ = item.reply.send(Ok(None));
                } else if self.queue.len() >= MAX_QUEUED {
                    let _ = item.reply.send(Err(ClientError::Busy));
                } else {
                    self.queue.push_back(item);
                    self.flush(inner);
                }
            }
            Command::Cancel { token, reply } => {
                let waiting = self.queue.iter().position(|q| q.token == token);
                let _ = reply.send(waiting.is_some_and(|index| self.queue.remove(index).is_some()));
            }
            Command::Paired { record, addresses, link, reply } => {
                // A request of the Mac that was paired before is not one of
                // this Mac: nothing of it is sent here.
                self.drop_queue(ClientError::Refused(Reason::Cancelled));
                self.set_mac(inner, record.clone());
                self.addresses = addresses.clone();
                let now = inner.now_ms();
                self.sup.as_mut().expect("set_mac made the supervisor").set_addresses(addresses, now);
                self.adopt(inner, record, link, now);
                // The state first: a call right after this one sees it.
                self.sync_state(inner);
                let _ = reply.send(Ok(()));
            }
            Command::Session { peer, link, reply } => {
                let now = inner.now_ms();
                if self.mac.as_ref().is_none_or(|mac| mac.id != peer.id) {
                    // Not the paired Mac any more (forgotten meanwhile).
                    let mut link = link;
                    let _ = link.send(&Message::Bye);
                    link.close();
                    self.sync_state(inner);
                    let _ = reply.send(Err(ClientError::NotPaired));
                } else {
                    self.adopt(inner, peer, link, now);
                    self.sync_state(inner);
                    let _ = reply.send(Ok(()));
                }
            }
            Command::Dialed { expected, outcome, session_at_start } => {
                // The Mac was replaced or forgotten while the dial ran.
                if self.mac.as_ref().is_none_or(|mac| mac.id != expected) {
                    if let Ok((_, mut link)) = outcome {
                        let _ = link.send(&Message::Bye);
                        link.close();
                    }
                    return;
                }
                let now = inner.now_ms();
                match outcome {
                    // A session came up meanwhile: the dial's result is the
                    // older one, and closing the live link for it would
                    // cost a request its answer.
                    Ok((_, mut link)) if dial_is_stale(session_at_start, self.session.as_ref().map(|s| s.serial)) => {
                        let _ = link.send(&Message::Bye);
                        link.close();
                    }
                    Ok((peer, link)) => self.adopt(inner, peer, link, now),
                    Err(_) if dial_is_stale(session_at_start, self.session.as_ref().map(|s| s.serial)) => {
                        // A session came up while this dial ran (a pairing,
                        // say): its refusal is older than that session and
                        // says nothing about it.
                    }
                    Err(DialFailure { reason, error, answered }) => {
                        if let Some(sup) = self.sup.as_mut() {
                            sup.dial_failed(now);
                        }
                        if is_forgotten(&DialFailure { reason: reason.clone(), error, answered }, expected) {
                            self.forgotten = true;
                            self.forgotten_at = self.addresses.clone();
                            if let Some(sup) = self.sup.as_mut() {
                                sup.set_addresses(Vec::new(), now);
                            }
                        }
                        self.note_error(reason);
                    }
                }
                self.sync_state(inner);
            }
            Command::Forget { reply } => {
                let result = match self.mac.take() {
                    Some(mac) => inner.cfg.store.remove_peer(mac.id).map_err(|e| ClientError::Store(e.to_string())),
                    None => Ok(()),
                };
                self.sup = None;
                self.forgotten = false;
                self.close_session();
                self.drop_queue(ClientError::NotPaired);
                {
                    let mut shared = inner.lock_shared();
                    shared.mac = None;
                    shared.devices = Vec::new();
                    shared.devices_problem = None;
                }
                // The state first: a request right after `forget` returns
                // must see "not paired", not the session that just ended.
                self.sync_state(inner);
                let _ = reply.send(result);
            }
            Command::Wake => self.wake(inner),
        }
    }

    /// Starts the session `link` established with `peer`, replacing the
    /// current one.
    fn adopt(&mut self, inner: &Arc<Inner>, peer: PeerRecord, mut link: Link, now: u64) {
        self.forgotten = false;
        self.end_session(inner, "replaced by a newer session");
        let serial = self.next_serial;
        self.next_serial += 1;
        let accepted = self.sup.as_mut().is_some_and(|sup| {
            matches!(sup.adopt(SessionKey { serial, initiator: inner.cfg.local.id }, now), Adopt::Accept { .. })
        });
        if !accepted {
            let _ = link.send(&Message::Bye);
            link.close();
            return;
        }
        let version = link.version();
        self.session = Some(Session { serial, link, version });
        // The session before it ended for this one: not an error to show.
        self.last_error = None;
        // The Mac may have been renamed.
        if let Some(mac) = self.mac.as_mut() {
            mac.name = peer.name.clone();
        }
        inner.lock_shared().mac = self.mac.clone();
    }

    /// Ends the session, if any, and returns its serial. A request that
    /// waited for its answer there is unanswered: nothing more comes for
    /// it on another link.
    fn end_session(&mut self, inner: &Arc<Inner>, reason: &str) -> Option<u64> {
        let mut session = self.session.take()?;
        let _ = session.link.send(&Message::Bye);
        session.link.close();
        self.probe = None;
        self.note_error(reason.to_owned());
        if let Some((request, _)) = self.awaiting.take() {
            emit(inner, ClientEvent::Unanswered(request));
        }
        Some(session.serial)
    }

    fn close_session(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = session.link.send(&Message::Bye);
            session.link.close();
        }
        self.probe = None;
        self.awaiting = None;
    }

    /// The link is gone (the peer closed it, a failure, a probe without an
    /// answer): the supervisor dials again.
    fn link_lost(&mut self, inner: &Arc<Inner>, reason: String) {
        let Some(serial) = self.end_session(inner, &reason) else {
            return;
        };
        let now = inner.now_ms();
        if let Some(sup) = self.sup.as_mut() {
            sup.closed(serial, now);
        }
    }

    fn drop_queue(&mut self, error: ClientError) {
        for item in self.queue.drain(..) {
            let _ = item.reply.send(Err(error.clone()));
        }
    }

    /// The app came back.
    fn wake(&mut self, inner: &Arc<Inner>) {
        let now = inner.now_ms();
        if let Some(session) = self.session.as_mut() {
            let token = now;
            match session.link.send(&Message::Ping { token }) {
                Ok(()) => self.probe = Some(Instant::now() + Duration::from_millis(inner.cfg.probe_wait_ms)),
                Err(reason) => self.link_lost(inner, reason),
            }
        } else if let Some(sup) = self.sup.as_mut() {
            sup.request_now(now);
        }
    }

    /// Dials, pings and drops, as the supervisor decides.
    fn supervise(&mut self, inner: &Arc<Inner>) {
        let decisions = self.sup.as_mut().map(|sup| sup.tick(inner.now_ms())).unwrap_or_default();
        for decision in decisions {
            match decision {
                Decision::Dial(addresses) => self.dial(inner, addresses),
                Decision::Ping(token) => {
                    if self.session.is_some() {
                        self.send(inner, Message::Ping { token });
                    }
                }
                Decision::Drop(serial) => {
                    if self.session.as_ref().is_some_and(|s| s.serial == serial) {
                        self.link_lost(inner, "nothing was heard from the Mac for too long".into());
                    }
                }
            }
        }
    }

    fn dial(&mut self, inner: &Arc<Inner>, addresses: Vec<SocketAddr>) {
        let Some(record) = self.mac.clone() else {
            return;
        };
        let Some(sender) = inner.send_channel() else {
            return;
        };
        let local = inner.cfg.local.clone();
        let entropy = (inner.cfg.entropy)();
        let session_at_start = self.session.as_ref().map(|s| s.serial);
        let spawned = thread::Builder::new().name("peer-link dial".into()).spawn(move || {
            let outcome =
                match Link::connect(&addresses, local, Mode::SessionInitiator { expected: record.clone() }, entropy) {
                    Err(e) => Err(DialFailure { reason: e, error: None, answered: None }),
                    Ok(mut link) => match link.establish(HANDSHAKE) {
                        Ok((peer, _)) => Ok((peer, link)),
                        Err(e) => {
                            let error = link.close_error().cloned();
                            let answered = link.peer_id();
                            link.close();
                            Err(DialFailure { reason: e, error, answered })
                        }
                    },
                };
            let _ = sender.send(Command::Dialed { expected: record.id, outcome, session_at_start });
        });
        if let Err(e) = spawned {
            // No thread for the dial: it counts as a failed one.
            if let Some(sup) = self.sup.as_mut() {
                sup.dial_failed(inner.now_ms());
            }
            self.note_error(format!("could not start the dial: {e}"));
        }
    }

    /// Reads what the Mac sent (waiting up to `tick`) and handles it.
    fn read(&mut self, inner: &Arc<Inner>, tick: Duration) {
        let Some(serial) = self.session.as_ref().map(|s| s.serial) else {
            return;
        };
        let received = self.session.as_mut().expect("checked above").link.recv(tick);
        let first = match received {
            Ok(None) => None,
            Ok(Some(message)) => Some(message),
            Err(reason) => return self.link_lost(inner, reason),
        };
        if let Some(message) = first {
            // Only a message counts as heard: silence must not, or the
            // supervisor would never ping, nor drop, a link gone quiet.
            if let Some(sup) = self.sup.as_mut() {
                sup.heard(serial, inner.now_ms());
            }
            // Anything from the Mac proves the link is alive.
            self.probe = None;
            self.on_message(inner, message);
        }
        while self.session.is_some() {
            let next = self.session.as_mut().and_then(|s| s.link.try_recv());
            let Some(message) = next else { return };
            self.on_message(inner, message);
        }
    }

    fn on_message(&mut self, inner: &Arc<Inner>, message: Message) {
        match message {
            // A phone has no devices for a Mac's users.
            Message::DeviceWhere { device } => {
                self.send(inner, Message::DeviceThere { device, paired: false, connected: false })
            }
            Message::Ping { token } => self.send(inner, Message::Pong { token }),
            Message::Devices { problem, devices } => {
                if self.awaiting.as_ref().is_some_and(|(r, _)| *r == Request::List) {
                    self.awaiting = None;
                }
                {
                    let mut shared = inner.lock_shared();
                    shared.devices = devices.clone();
                    shared.devices_problem = problem;
                }
                emit(inner, ClientEvent::Devices { problem, devices });
            }
            Message::DeviceEvent { id, device, event, reason } => {
                let answers = self.awaiting.as_ref().is_some_and(
                    |(r, _)| matches!(r, Request::Release { id: i, .. } | Request::TakeBack { id: i, .. } if *i == id),
                );
                if answers {
                    self.awaiting = None;
                }
                emit(inner, ClientEvent::DeviceEvent { id, device, event, reason });
            }
            Message::Bye => self.link_lost(inner, "the Mac closed the connection".into()),
            // `Pong`, a repeated `PeerInfo`, and the Mac-to-Mac handoff
            // messages, which never reach a phone: it answers `DeviceWhere`
            // with "not paired", and the Mac refuses the handoff there.
            _ => {}
        }
    }

    /// Sends on the session; a failure ends it.
    fn send(&mut self, inner: &Arc<Inner>, message: Message) {
        let sent = self.session.as_mut().map(|s| s.link.send(&message));
        if let Some(Err(reason)) = sent {
            self.link_lost(inner, reason);
        }
    }

    /// A request without its answer in time; a probe without an answer.
    fn deadlines(&mut self, inner: &Arc<Inner>) {
        let now = Instant::now();
        if self.awaiting.as_ref().is_some_and(|(_, deadline)| now >= *deadline) {
            let (request, _) = self.awaiting.take().expect("checked above");
            emit(inner, ClientEvent::Unanswered(request));
        }
        if self.probe.is_some_and(|deadline| now >= deadline) {
            self.link_lost(inner, "no answer from the Mac after the app came back".into());
        }
    }

    /// Sends what can go out: a report whenever a session is up (it never
    /// waits), one other request at a time (the next goes once the Mac
    /// answered the last one). Items a session that came up cannot carry
    /// are refused; items that waited for a session too long fail.
    fn flush(&mut self, inner: &Arc<Inner>) {
        let answer_wait = Duration::from_millis(inner.cfg.answer_wait_ms);
        let mut index = 0;
        while index < self.queue.len() {
            let refusal = match (&self.session, self.forgotten) {
                (_, true) => Some(ClientError::Refused(Reason::NotPaired)),
                (None, _) if self.mac.is_none() => Some(ClientError::NotPaired),
                (Some(session), _) if session.version < PHONE_HANDOFF_VERSION => {
                    Some(ClientError::NeedsUpdate { version: session.version })
                }
                (None, _) if Instant::now() >= self.queue[index].deadline => Some(ClientError::NotConnected),
                _ => None,
            };
            if let Some(error) = refusal {
                let item = self.queue.remove(index).expect("indexed above");
                let _ = item.reply.send(Err(error));
                continue;
            }
            // Without a session nothing goes out. With one, a report goes
            // at once; another request only when none awaits its answer.
            let ready = match &self.session {
                None => false,
                Some(_) => self.queue[index].kind.request().is_none() || self.awaiting.is_none(),
            };
            if !ready {
                index += 1;
                continue;
            }
            let message = self.queue[index].kind.message();
            let sent = self.session.as_mut().map(|s| s.link.send(&message));
            match sent {
                Some(Ok(())) => {
                    let item = self.queue.remove(index).expect("indexed above");
                    if let Some(request) = item.kind.request() {
                        self.awaiting = Some((request, Instant::now() + answer_wait));
                    }
                    let _ = item.reply.send(Ok(item.kind.id()));
                }
                Some(Err(reason)) => return self.link_lost(inner, reason),
                None => return,
            }
        }
    }

    /// The thread ends: the session is closed and nothing is left waiting.
    fn finish(&mut self) {
        self.close_session();
        self.drop_queue(ClientError::Stopped);
    }
}

#[cfg(test)]
mod tests;
