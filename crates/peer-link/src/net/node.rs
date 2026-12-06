//! The long-lived `peer-link` node of the tray app (M8.2): one listener,
//! a pairing window on demand, and one authenticated session per paired
//! peer that comes back after drops ([`Supervisor`]). Handoffs run over
//! the current session; their progress and results are kept for the UI.
//!
//! Threads: an accept loop, a supervisor loop (dials, pings, timeouts,
//! refreshes), one thread per handshake and one per session. Every
//! session thread owns its [`Runner`], so all handoff state of a session
//! lives on one thread; the node's shared state only mirrors it.

use std::collections::{BTreeMap, VecDeque};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::claims::{DeviceClaims, HoldOffs};
use super::link::Link;
use super::runner::{Finished, Plan, PhoneEvent, Runner, RunnerEvent};
use super::transport::Transport;
use super::EntropyFactory;
use crate::connection::LocalPeer;
use crate::handoff::phone;
use crate::handoff::{HandoffManager, Outcome, Role, Timeouts};
use crate::pairing::{OneTimeCode, PairingWindow};
use crate::supervisor::{Adopt, Decision, LinkStatus, ReconnectPolicy, SessionKey, Supervisor};
use crate::{DeviceAddress, DeviceControl, DeviceInfo, DeviceKind, HandoffId, KeyStore, Message, Mode, PeerId, PeerRecord, Reason};

/// The handshake must finish within this.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Finished handoffs kept for the UI. The views show as many, so that
/// nothing is lost between two reads.
pub const HISTORY: usize = 20;

/// What a node runs with.
#[derive(Clone)]
pub struct NodeConfig {
    pub store: Arc<dyn KeyStore>,
    pub devices: Arc<dyn DeviceControl>,
    pub local: LocalPeer,
    pub entropy: EntropyFactory,
    pub timeouts: Timeouts,
    pub policy: ReconnectPolicy,
    /// How long a handoff waits for a session to the peer before it fails.
    pub connect_wait_ms: u64,
    /// How often this computer's device list is read and online peers
    /// are asked about those devices.
    pub refresh_ms: u64,
    /// Turn length of the internal loops (tests use a short one).
    pub tick_ms: u64,
    /// The hold-off after a phone handoff released a device
    /// (`docs/phone-handoff.md`, section 6.2).
    pub phone_timings: phone::Timings,
}

impl NodeConfig {
    /// Defaults for everything but the dependencies.
    pub fn new(store: Arc<dyn KeyStore>, devices: Arc<dyn DeviceControl>, local: LocalPeer, entropy: EntropyFactory) -> Self {
        Self {
            store,
            devices,
            local,
            entropy,
            timeouts: Timeouts::default(),
            policy: ReconnectPolicy::default(),
            connect_wait_ms: 8_000,
            refresh_ms: 10_000,
            tick_ms: 100,
            phone_timings: phone::Timings::default(),
        }
    }
}

/// A peer's view of one of this computer's devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteDevice {
    pub paired: bool,
    pub connected: bool,
}

/// One paired computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub id: PeerId,
    pub name: String,
    pub link: LinkStatus,
    /// What the peer last said about this computer's devices (empty while
    /// offline).
    pub devices: BTreeMap<DeviceAddress, RemoteDevice>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffState {
    /// Waiting for a session to the peer.
    Waiting,
    Running,
    Done(Outcome),
    /// Never reached the peer (offline) or could not start.
    Failed(String),
}

impl HandoffState {
    pub fn is_over(&self) -> bool {
        matches!(self, HandoffState::Done(_) | HandoffState::Failed(_))
    }
}

/// A handoff this node took part in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRecord {
    pub id: HandoffId,
    pub peer: PeerId,
    pub peer_name: String,
    pub address: DeviceAddress,
    pub device_name: String,
    pub role: Role,
    /// Started on this computer (not by the peer).
    pub local: bool,
    pub state: HandoffState,
}

/// A request a peer made with the phone handoff (release to it, or
/// take-back), as this computer served it. Newest last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneHandoffRecord {
    pub id: HandoffId,
    pub peer: PeerId,
    pub peer_name: String,
    /// The device's name as this computer shows it (never its address).
    pub device_name: String,
    pub request: phone::Request,
    /// `None` while the request runs.
    pub outcome: Option<phone::Outcome>,
}

/// An open pairing window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingStatus {
    /// `123 456`.
    pub code: String,
    pub expires_in_ms: u64,
}

/// Everything the UI shows, read in one go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSnapshot {
    pub id: PeerId,
    pub name: String,
    pub port: u16,
    pub pairing: Option<PairingStatus>,
    pub peers: Vec<PeerStatus>,
    /// This computer's paired Bluetooth devices (last read).
    pub devices: Vec<DeviceInfo>,
    pub devices_error: Option<String>,
    /// Newest first.
    pub handoffs: Vec<HandoffRecord>,
    /// The phone handoffs of all peers, newest first.
    pub phone_handoffs: Vec<PhoneHandoffRecord>,
    /// The last thing worth telling the user (a pairing, a failure).
    pub notice: Option<String>,
}

enum Command {
    Start { id: HandoffId, address: DeviceAddress, kind: DeviceKind, plan: Plan },
    Query(Vec<DeviceAddress>),
    Ping(u64),
    Close,
}

struct SessionHandle {
    serial: u64,
    tx: Sender<Command>,
}

struct Pending {
    id: HandoffId,
    address: DeviceAddress,
    kind: DeviceKind,
    plan: Plan,
    deadline: u64,
}

struct Slot {
    record: PeerRecord,
    sup: Supervisor,
    current: Option<SessionHandle>,
    pending: Vec<Pending>,
    remote: BTreeMap<DeviceAddress, RemoteDevice>,
    last_error: Option<String>,
    last_refresh: u64,
}

struct State {
    peers: BTreeMap<PeerId, Slot>,
    pairing: Option<(PairingWindow, String)>,
    next_serial: u64,
    handoffs: VecDeque<HandoffRecord>,
    phone_handoffs: VecDeque<PhoneHandoffRecord>,
    devices: Vec<DeviceInfo>,
    devices_error: Option<String>,
    devices_read_at: Option<u64>,
    notice: Option<String>,
}

struct Inner {
    cfg: NodeConfig,
    port: u16,
    started: Instant,
    stop: AtomicBool,
    claims: DeviceClaims,
    holdoffs: HoldOffs,
    state: Mutex<State>,
}

/// A running node; clones share it.
#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

impl Node {
    /// Starts the node on `listener` (bound by the caller: any address,
    /// any port) and loads the paired peers from the key store.
    pub fn start(cfg: NodeConfig, listener: TcpListener) -> Result<Node, String> {
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let peers = cfg.store.peers().map_err(|e| e.to_string())?;
        let mut slots = BTreeMap::new();
        for record in peers {
            slots.insert(record.id, new_slot(&cfg, record));
        }
        let state = State {
            peers: slots,
            pairing: None,
            next_serial: 1,
            handoffs: VecDeque::new(),
            phone_handoffs: VecDeque::new(),
            devices: Vec::new(),
            devices_error: None,
            devices_read_at: None,
            notice: None,
        };
        let inner = Arc::new(Inner { cfg, port, started: Instant::now(), stop: AtomicBool::new(false), claims: DeviceClaims::new(), holdoffs: HoldOffs::new(), state: Mutex::new(state) });
        let accept = Arc::clone(&inner);
        std::thread::Builder::new().name("peer-link accept".into()).spawn(move || accept_loop(accept, listener)).map_err(|e| e.to_string())?;
        let supervise = Arc::clone(&inner);
        std::thread::Builder::new().name("peer-link supervisor".into()).spawn(move || supervisor_loop(supervise)).map_err(|e| e.to_string())?;
        Ok(Node { inner })
    }

    pub fn id(&self) -> PeerId {
        self.inner.cfg.local.id
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    /// Stops accepting and dialing and closes every session (running
    /// handoffs follow the link-loss rules).
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let mut state = self.inner.lock();
        if let Some((window, _)) = state.pairing.take() {
            window.close();
        }
        for slot in state.peers.values_mut() {
            if let Some(session) = slot.current.take() {
                let _ = session.tx.send(Command::Close);
            }
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopping()
    }

    /// Where `peer` can be dialed now (discovery, a manual address); empty
    /// when it is not known.
    pub fn set_addresses(&self, peer: PeerId, addresses: Vec<SocketAddr>) {
        let now = self.inner.now_ms();
        if let Some(slot) = self.inner.lock().peers.get_mut(&peer) {
            slot.sup.set_addresses(addresses, now);
        }
    }

    /// Opens a pairing window and returns its code (`123 456`). A window
    /// already open is replaced.
    pub fn open_pairing(&self) -> String {
        let code = OneTimeCode::generate((self.inner.cfg.entropy)().as_mut());
        let display = code.display();
        let window = PairingWindow::open(code, self.inner.now_ms());
        let mut state = self.inner.lock();
        if let Some((old, _)) = state.pairing.replace((window, display.clone())) {
            old.close();
        }
        display
    }

    pub fn close_pairing(&self) {
        if let Some((window, _)) = self.inner.lock().pairing.take() {
            window.close();
        }
    }

    /// Pairs with the computer showing `code` at one of `addresses`
    /// (blocks for the handshake). The pairing connection stays open as
    /// the first session.
    pub fn pair_with(&self, addresses: &[SocketAddr], code: &str) -> Result<PeerRecord, String> {
        let code = OneTimeCode::parse(code).map_err(|e| e.to_string())?;
        let inner = &self.inner;
        let mut link = Link::connect(addresses, inner.cfg.local.clone(), Mode::PairInitiator { code }, (inner.cfg.entropy)())?;
        let (peer, paired) = link.establish(HANDSHAKE)?;
        if !paired {
            link.close();
            return Err("the other computer did not pair".into());
        }
        inner.on_paired(&peer, addresses.to_vec())?;
        Inner::adopt(inner, peer.clone(), link, inner.cfg.local.id);
        Ok(peer)
    }

    /// Removes a paired computer here (its key is deleted; the other
    /// computer keeps its record until it forgets this one too).
    pub fn forget(&self, peer: PeerId) -> Result<(), String> {
        self.inner.cfg.store.remove_peer(peer).map_err(|e| e.to_string())?;
        let mut state = self.inner.lock();
        if let Some(mut slot) = state.peers.remove(&peer) {
            if let Some(session) = slot.current.take() {
                let _ = session.tx.send(Command::Close);
            }
        }
        // Forgetting a peer is withdrawing its consent: it must not keep
        // a device away from this computer either. Its hold-offs end; the
        // session that keeps them notices and reports them as
        // interrupted.
        self.inner.holdoffs.forget_peer(peer);
        // Queued moves never reach a session now; running ones still
        // report their real end through the closing session.
        for h in state.handoffs.iter_mut().filter(|h| h.peer == peer && !h.state.is_over()) {
            h.state = HandoffState::Failed("the computer was forgotten".into());
        }
        Ok(())
    }

    /// Reads this computer's paired devices now and asks online peers
    /// about them.
    pub fn refresh_devices(&self) {
        self.inner.read_devices();
        let now = self.inner.now_ms();
        let mut state = self.inner.lock();
        let addresses: Vec<DeviceAddress> = state.devices.iter().map(|d| d.address).collect();
        for slot in state.peers.values_mut() {
            if let Some(session) = &slot.current {
                let _ = session.tx.send(Command::Query(addresses.clone()));
                slot.last_refresh = now;
            }
        }
    }

    /// Starts moving `address`: [`Plan::Give`] sends it to `peer`,
    /// [`Plan::Take`] brings it here from `peer`. Returns at once; the
    /// progress shows in [`snapshot`](Self::snapshot).
    pub fn start_handoff(&self, peer: PeerId, address: DeviceAddress, plan: Plan) -> Result<HandoffId, String> {
        let started = self.start_handoff_inner(peer, address, plan);
        match &started {
            Ok(id) => log::info!("{id:?}: {plan:?} of {address} with peer {peer:?} requested"),
            Err(error) => log::warn!("{plan:?} of {address} with peer {peer:?} refused here: {error}"),
        }
        started
    }

    fn start_handoff_inner(&self, peer: PeerId, address: DeviceAddress, plan: Plan) -> Result<HandoffId, String> {
        let inner = &self.inner;
        let info = inner.cfg.devices.device(address).map_err(|e| format!("{address}: {e}"))?;
        if plan == Plan::Give && !info.connected {
            return Err(format!("{} is not connected here, so there is nothing to move", info.name));
        }
        // Checked before the peer is asked: it would release the device
        // and then have to take it back.
        if plan == Plan::Take && !inner.cfg.devices.powered() {
            return Err(format!("Bluetooth is off on this Mac: turn it on, then bring {} here", info.name));
        }
        let mut raw = [0u8; 16];
        (inner.cfg.entropy)().fill(&mut raw);
        let id = HandoffId(raw);
        let now = inner.now_ms();
        let mut state = inner.lock();
        let busy = state.handoffs.iter().any(|h| h.address == address && !h.state.is_over()) || inner.claims.is_claimed(address);
        if busy {
            return Err(format!("{} is already being moved", info.name));
        }
        let slot = state.peers.get_mut(&peer).ok_or("that computer is not paired")?;
        let peer_name = slot.record.name.clone();
        let command = Command::Start { id, address, kind: info.kind, plan };
        let waiting = match &slot.current {
            Some(session) => {
                let _ = session.tx.send(command);
                false
            }
            None => {
                log::info!("{id:?}: no session with {peer_name} yet: queued until one is up");
                slot.pending.push(Pending { id, address, kind: info.kind, plan, deadline: now + inner.cfg.connect_wait_ms });
                slot.sup.request_now(now);
                true
            }
        };
        let role = if plan == Plan::Take { Role::Taker } else { Role::Releaser };
        let record = HandoffRecord {
            id,
            peer,
            peer_name,
            address,
            device_name: info.name,
            role,
            local: true,
            state: if waiting { HandoffState::Waiting } else { HandoffState::Running },
        };
        state.push_record(record);
        Ok(id)
    }

    /// Waits until handoff `id` is over (tests, the CLI).
    pub fn wait_handoff(&self, id: HandoffId, timeout: Duration) -> Option<HandoffRecord> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(h) = self.inner.lock().handoffs.iter().find(|h| h.id == id) {
                if h.state.is_over() {
                    return Some(h.clone());
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn snapshot(&self) -> NodeSnapshot {
        let now = self.inner.now_ms();
        let state = self.inner.lock();
        let pairing = state.pairing.as_ref().filter(|(w, _)| w.is_open(now)).map(|(w, code)| PairingStatus {
            code: code.clone(),
            expires_in_ms: w.expires_at_ms().saturating_sub(now),
        });
        let peers = state
            .peers
            .values()
            .map(|slot| PeerStatus {
                id: slot.record.id,
                name: slot.record.name.clone(),
                link: slot.sup.status(),
                devices: slot.remote.clone(),
                last_error: slot.last_error.clone(),
            })
            .collect();
        NodeSnapshot {
            id: self.inner.cfg.local.id,
            name: self.inner.cfg.local.name.clone(),
            port: self.inner.port,
            pairing,
            peers,
            devices: state.devices.clone(),
            devices_error: state.devices_error.clone(),
            handoffs: state.handoffs.iter().rev().cloned().collect(),
            phone_handoffs: state.phone_handoffs.iter().rev().cloned().collect(),
            notice: state.notice.clone(),
        }
    }

    /// Hands an already accepted transport to the node (in-memory tests;
    /// the accept loop does the same with TCP streams).
    pub fn accept(&self, transport: Box<dyn Transport>) {
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || handshake(inner, transport));
    }

    /// Opens a session to `peer` over an already connected transport
    /// (in-memory tests; the supervisor dials TCP itself).
    pub fn connect_over(&self, peer: PeerId, transport: Box<dyn Transport>) -> Result<(), String> {
        let inner = &self.inner;
        let record = inner.lock().peers.get(&peer).map(|s| s.record.clone()).ok_or("that computer is not paired")?;
        let mut link = Link::start(transport, inner.cfg.local.clone(), Mode::SessionInitiator { expected: record }, (inner.cfg.entropy)())?;
        let (peer, _) = link.establish(HANDSHAKE)?;
        Inner::adopt(inner, peer, link, inner.cfg.local.id);
        Ok(())
    }
}

fn new_slot(cfg: &NodeConfig, record: PeerRecord) -> Slot {
    Slot {
        sup: Supervisor::new(cfg.local.id, record.id, cfg.policy),
        record,
        current: None,
        pending: Vec::new(),
        remote: BTreeMap::new(),
        last_error: None,
        last_refresh: 0,
    }
}

impl State {
    fn push_record(&mut self, record: HandoffRecord) {
        self.handoffs.push_back(record);
        while self.handoffs.len() > HISTORY {
            match self.handoffs.iter().position(|h| h.state.is_over()) {
                Some(i) => {
                    self.handoffs.remove(i);
                }
                None => break,
            }
        }
    }

    fn device_name(&self, address: DeviceAddress) -> String {
        self.devices.iter().find(|d| d.address == address).map(|d| d.name.clone()).unwrap_or_else(|| address.to_string())
    }

    /// The name a peer's request may be shown with: the device's name
    /// (`suggested` as read for the request, else the node's list), never
    /// its address.
    fn shown_device_name(&self, address: DeviceAddress, suggested: &str) -> String {
        let name = match suggested.trim() {
            "" => self.devices.iter().find(|d| d.address == address).map(|d| d.name.as_str()).unwrap_or_default(),
            _ => suggested,
        };
        crate::device::shown_name(name).to_owned()
    }

    fn peer_name(&self, peer: PeerId) -> String {
        self.peers.get(&peer).map(|s| s.record.name.clone()).unwrap_or_default()
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Reads the device list (outside the state lock: IOBluetooth can be
    /// slow).
    fn read_devices(&self) {
        let result = self.cfg.devices.paired_devices();
        let now = self.now_ms();
        let mut state = self.lock();
        state.devices_read_at = Some(now);
        match result {
            Ok(devices) => {
                state.devices = devices;
                state.devices_error = None;
            }
            Err(e) => state.devices_error = Some(e.to_string()),
        }
    }

    /// Saves a new pairing and starts supervising the peer.
    fn on_paired(&self, peer: &PeerRecord, addresses: Vec<SocketAddr>) -> Result<(), String> {
        self.cfg.store.put_peer(peer).map_err(|e| e.to_string())?;
        let now = self.now_ms();
        let mut state = self.lock();
        if let Some((window, _)) = state.pairing.take() {
            window.close();
        }
        // A peer paired again may keep devices away again (it was forgotten
        // before, maybe while a release of its was running).
        self.holdoffs.paired_again(peer.id);
        let slot = state.peers.entry(peer.id).or_insert_with(|| new_slot(&self.cfg, peer.clone()));
        slot.record = peer.clone();
        if !addresses.is_empty() {
            slot.sup.set_addresses(addresses, now);
        }
        state.notice = Some(format!("Paired with {}", peer.name));
        Ok(())
    }

    /// An authenticated session with `peer` is up; keep it or close it
    /// (crossing sessions, [`Supervisor::adopt`]).
    fn adopt(inner: &Arc<Inner>, peer: PeerRecord, mut link: Link, initiator: PeerId) {
        let now = inner.now_ms();
        let mut state = inner.lock();
        if inner.stopping() {
            drop(state);
            let _ = link.send(&Message::Bye);
            link.close();
            return;
        }
        let serial = state.next_serial;
        state.next_serial += 1;
        let addresses: Vec<DeviceAddress> = state.devices.iter().map(|d| d.address).collect();
        let Some(slot) = state.peers.get_mut(&peer.id) else {
            // Forgotten during the handshake.
            drop(state);
            let _ = link.send(&Message::Bye);
            link.close();
            return;
        };
        match slot.sup.adopt(SessionKey { serial, initiator }, now) {
            Adopt::Reject => {
                drop(state);
                let _ = link.send(&Message::Bye);
                link.close();
            }
            Adopt::Accept { replaced } => {
                if let Some(old) = slot.current.take() {
                    if Some(old.serial) == replaced {
                        let _ = old.tx.send(Command::Close);
                    }
                }
                slot.record.name = peer.name.clone();
                slot.last_error = None;
                let (tx, rx) = channel();
                for p in slot.pending.drain(..) {
                    let _ = tx.send(Command::Start { id: p.id, address: p.address, kind: p.kind, plan: p.plan });
                }
                let _ = tx.send(Command::Query(addresses));
                slot.last_refresh = now;
                slot.current = Some(SessionHandle { serial, tx });
                let peer_id = peer.id;
                drop(state);
                let session = Arc::clone(inner);
                std::thread::spawn(move || session_loop(session, peer_id, serial, link, rx));
            }
        }
    }

    /// Session `serial` ended. Starts that reached it too late go to the
    /// session that replaced it, or wait for the next one (the sender
    /// holds the state lock, so after `current` is cleared here no new
    /// command can arrive).
    fn session_closed(&self, peer: PeerId, serial: u64, rx: &Receiver<Command>) {
        let now = self.now_ms();
        let mut state = self.lock();
        let mut requeued = Vec::new();
        if let Some(slot) = state.peers.get_mut(&peer) {
            if slot.current.as_ref().is_some_and(|s| s.serial == serial) {
                slot.current = None;
                slot.remote.clear();
            }
            slot.sup.closed(serial, now);
            let mut waiting = false;
            while let Ok(command) = rx.try_recv() {
                if let Command::Start { id, address, kind, plan } = command {
                    requeued.push(id);
                    // A replacement is already up (`adopt` flushed
                    // `pending` before this one ended): hand it over.
                    let start = Command::Start { id, address, kind, plan };
                    let forwarded = slot.current.as_ref().is_some_and(|s| s.tx.send(start).is_ok());
                    if !forwarded {
                        slot.pending.push(Pending { id, address, kind, plan, deadline: now + self.cfg.connect_wait_ms });
                        waiting = true;
                    }
                }
            }
            if waiting {
                slot.sup.request_now(now);
            }
        }
        for h in state.handoffs.iter_mut().filter(|h| requeued.contains(&h.id)) {
            h.state = HandoffState::Waiting;
        }
    }

    fn on_event(&self, peer: PeerId, event: RunnerEvent) {
        let mut state = self.lock();
        match event {
            RunnerEvent::Started { id, address, role } => {
                if !state.handoffs.iter().any(|h| h.id == id) {
                    let peer_name = state.peers.get(&peer).map(|s| s.record.name.clone()).unwrap_or_default();
                    let device_name = state.device_name(address);
                    state.push_record(HandoffRecord { id, peer, peer_name, address, device_name, role, local: false, state: HandoffState::Running });
                }
            }
            RunnerEvent::Finished(Finished { id, address, role, outcome }) => {
                match state.handoffs.iter_mut().find(|h| h.id == id) {
                    Some(h) => h.state = HandoffState::Done(outcome),
                    None => {
                        let peer_name = state.peers.get(&peer).map(|s| s.record.name.clone()).unwrap_or_default();
                        let device_name = state.device_name(address);
                        let record = HandoffRecord { id, peer, peer_name, address, device_name, role, local: false, state: HandoffState::Done(outcome) };
                        state.push_record(record);
                    }
                }
                // Re-read the device list soon.
                state.devices_read_at = None;
            }
            RunnerEvent::DeviceState { address, paired, connected } => {
                if let Some(slot) = state.peers.get_mut(&peer) {
                    slot.remote.insert(address, RemoteDevice { paired, connected });
                }
            }
            RunnerEvent::Phone(PhoneEvent::Started { id, address, request, device_name }) => {
                if !state.phone_handoffs.iter().any(|h| h.id == id) {
                    let record = PhoneHandoffRecord {
                        id,
                        peer,
                        peer_name: state.peer_name(peer),
                        device_name: state.shown_device_name(address, &device_name),
                        request,
                        outcome: None,
                    };
                    state.phone_handoffs.push_back(record);
                    while state.phone_handoffs.len() > HISTORY {
                        state.phone_handoffs.remove(0);
                    }
                }
            }
            RunnerEvent::Phone(PhoneEvent::Finished { id, address, request, outcome }) => {
                // A late device call may correct an outcome that was
                // already reported: the record follows.
                // A late device call corrects an outcome that was already
                // reported; a hold-off that another request ended does not
                // undo that.
                let correction = matches!(outcome, phone::Outcome::MovedToPeer | phone::Outcome::BackHere | phone::Outcome::Nowhere);
                match state.phone_handoffs.iter_mut().find(|h| h.id == id) {
                    // A request sent twice under the same id is refused as
                    // busy the second time: the first one still runs, and
                    // its record is not touched by the refusal.
                    Some(_) if outcome == phone::Outcome::Failed(Reason::Busy) => {}
                    Some(h) if h.outcome.is_some() && (!correction || h.outcome == Some(outcome)) => {}
                    Some(h) => {
                        h.request = request;
                        h.outcome = Some(outcome);
                    }
                    None => {
                        let record = PhoneHandoffRecord {
                            id,
                            peer,
                            peer_name: state.peer_name(peer),
                            device_name: state.shown_device_name(address, ""),
                            request,
                            outcome: Some(outcome),
                        };
                        state.phone_handoffs.push_back(record);
                    }
                }
                while state.phone_handoffs.len() > HISTORY {
                    state.phone_handoffs.remove(0);
                }
                // The device changed sides: read the list again soon.
                state.devices_read_at = None;
            }
        }
    }

    fn set_running(&self, id: HandoffId, result: Result<(), Reason>) {
        let mut state = self.lock();
        if let Some(h) = state.handoffs.iter_mut().find(|h| h.id == id) {
            h.state = match result {
                Ok(()) => HandoffState::Running,
                Err(reason) => HandoffState::Done(Outcome::Refused(reason)),
            };
        }
    }
}

fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    let tick = Duration::from_millis(inner.cfg.tick_ms.clamp(5, 200));
    while !inner.stopping() {
        match listener.accept() {
            Ok((stream, _)) => {
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                stream.set_nodelay(true).ok();
                let inner = Arc::clone(&inner);
                std::thread::spawn(move || handshake(inner, Box::new(stream)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(tick),
            Err(_) => std::thread::sleep(tick),
        }
    }
}

/// The responder side of one incoming connection: a session from a
/// paired peer, or a pairing while the window is open.
fn handshake(inner: Arc<Inner>, transport: Box<dyn Transport>) {
    let known = match inner.cfg.store.peers() {
        Ok(known) => known,
        Err(_) => return,
    };
    let window = inner.lock().pairing.as_ref().map(|(w, _)| w.clone());
    let mode = Mode::Responder { window: window.clone(), known };
    let Ok(mut link) = Link::start(transport, inner.cfg.local.clone(), mode, (inner.cfg.entropy)()) else { return };
    match link.establish(HANDSHAKE) {
        Ok((peer, paired)) => {
            if paired && inner.on_paired(&peer, Vec::new()).is_err() {
                link.close();
                return;
            }
            let initiator = peer.id;
            Inner::adopt(&inner, peer, link, initiator);
        }
        Err(e) => {
            // A failed pairing attempt burns the code; say so. Decided by
            // what this connection did, not by the node's state: the
            // supervisor drops a spent window on its own tick, which may
            // come first.
            if link.took_pairing_code() {
                let mut state = inner.lock();
                let ours = |w: &PairingWindow| window.as_ref().is_some_and(|mine| mine.same_window(w));
                if state.pairing.as_ref().is_some_and(|(w, _)| ours(w)) {
                    state.pairing = None;
                }
                state.notice = Some(format!("Pairing failed: {e}"));
            }
        }
    }
}

fn dial(inner: Arc<Inner>, record: PeerRecord, addresses: Vec<SocketAddr>) {
    let result = Link::connect(&addresses, inner.cfg.local.clone(), Mode::SessionInitiator { expected: record.clone() }, (inner.cfg.entropy)())
        .and_then(|mut link| link.establish(HANDSHAKE).map(|(peer, _)| (peer, link)));
    match result {
        Ok((peer, link)) => Inner::adopt(&inner, peer, link, inner.cfg.local.id),
        Err(e) => {
            let now = inner.now_ms();
            if let Some(slot) = inner.lock().peers.get_mut(&record.id) {
                slot.sup.dial_failed(now);
                slot.last_error = Some(e);
            }
        }
    }
}

fn supervisor_loop(inner: Arc<Inner>) {
    let tick = Duration::from_millis(inner.cfg.tick_ms.max(1));
    while !inner.stopping() {
        let due = inner.lock().devices_read_at.is_none_or(|at| inner.now_ms().saturating_sub(at) >= inner.cfg.refresh_ms);
        if due {
            inner.read_devices();
        }
        let now = inner.now_ms();
        let mut dials = Vec::new();
        {
            let mut state = inner.lock();
            if state.pairing.as_ref().is_some_and(|(w, _)| !w.is_open(now)) {
                state.pairing = None;
            }
            let addresses: Vec<DeviceAddress> = state.devices.iter().map(|d| d.address).collect();
            let mut expired = Vec::new();
            for slot in state.peers.values_mut() {
                for decision in slot.sup.tick(now) {
                    match decision {
                        Decision::Dial(to) => dials.push((slot.record.clone(), to)),
                        Decision::Ping(serial) => {
                            if let Some(session) = slot.current.as_ref().filter(|s| s.serial == serial) {
                                let _ = session.tx.send(Command::Ping(slot.sup.ping_token()));
                            }
                        }
                        Decision::Drop(serial) => {
                            if let Some(session) = slot.current.as_ref().filter(|s| s.serial == serial) {
                                let _ = session.tx.send(Command::Close);
                            }
                        }
                    }
                }
                if let Some(session) = &slot.current {
                    if now.saturating_sub(slot.last_refresh) >= inner.cfg.refresh_ms {
                        let _ = session.tx.send(Command::Query(addresses.clone()));
                        slot.last_refresh = now;
                    }
                }
                let name = slot.record.name.clone();
                slot.pending.retain(|p| {
                    let keep = p.deadline > now;
                    if !keep {
                        expired.push((p.id, name.clone()));
                    }
                    keep
                });
            }
            for (id, name) in expired {
                if let Some(h) = state.handoffs.iter_mut().find(|h| h.id == id) {
                    h.state = HandoffState::Failed(format!("could not reach {name}"));
                }
            }
        }
        for (record, to) in dials {
            let inner = Arc::clone(&inner);
            std::thread::spawn(move || dial(inner, record, to));
        }
        std::thread::sleep(tick);
    }
}

fn session_loop(inner: Arc<Inner>, peer: PeerId, serial: u64, link: Link, rx: Receiver<Command>) {
    let manager = HandoffManager::new(inner.cfg.local.id, peer, inner.cfg.timeouts);
    let mut runner =
        Runner::with_claims(link, manager, Arc::clone(&inner.cfg.devices), inner.claims.clone(), serial).phone_handoff(inner.holdoffs.clone(), inner.cfg.timeouts, inner.cfg.phone_timings);
    let wait = Duration::from_millis(inner.cfg.tick_ms.clamp(5, 50));
    let mut seen = 0;
    log::info!("session {serial} with peer {peer:?} is up");
    loop {
        // Once the link is gone, commands stay queued: starts move to the
        // next session (`session_closed`).
        while !runner.link_lost() {
            match rx.try_recv() {
                Ok(Command::Start { id, address, kind, plan }) => {
                    let result = runner.start(id, address, kind, plan);
                    inner.set_running(id, result);
                }
                Ok(Command::Query(addresses)) => runner.query_devices(&addresses),
                Ok(Command::Ping(token)) => runner.send(&Message::Ping { token }),
                Ok(Command::Close) => runner.close(),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    runner.close();
                    break;
                }
            }
        }
        if inner.stopping() {
            runner.close();
        }
        for event in runner.step(wait) {
            if let RunnerEvent::Finished(f) = &event {
                // The device moved: ask the peer where it is now.
                runner.query_devices(&[f.address]);
            }
            inner.on_event(peer, event);
        }
        if runner.received() != seen {
            seen = runner.received();
            let now = inner.now_ms();
            if let Some(slot) = inner.lock().peers.get_mut(&peer) {
                slot.sup.heard(serial, now);
            }
        }
        if runner.link_lost() && runner.is_quiet() {
            break;
        }
    }
    log::info!("session {serial} with peer {peer:?} is closed");
    inner.session_closed(peer, serial, &rx);
}

#[cfg(test)]
mod tests;
