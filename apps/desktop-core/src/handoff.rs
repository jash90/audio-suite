//! The "Devices" tab (M8.2, `docs/m8-spec.md`): handing Bluetooth
//! headphones and Apple keyboards, trackpads and mice over between the
//! user's Macs with `peer-link`.
//!
//! [`PeerPanel`] owns a [`Node`] (started only after the user turns the
//! feature on, since it reads the keychain and Bluetooth), advertises it
//! as `_audiosuite-peer._tcp` and feeds the addresses it browses to the
//! node. A background thread does that while the node runs, whether the
//! window is open or not, so paired Macs find each other again after a
//! restart. Everything the window shows is [`PeersView`], built by the
//! pure [`build_view`]. The panel has its own lock, separate from
//! [`crate::AppCore`]: pairing and moving block for seconds and must not
//! stall the audio side.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use discovery::{AdvertisementHandle, BrowseEvent, Discovery};
use peer_link::connection::LocalPeer;
use peer_link::discovery::{advertisement, parse_announcement, PeerAnnouncement, PEER_SERVICE_TYPE};
use peer_link::handoff::phone::{Outcome as PhoneOutcome, Request as PhoneRequest};
use peer_link::handoff::{Outcome, Role, Timeouts};
use peer_link::net::node::{HandoffRecord, HandoffState, NodeSnapshot, PhoneHandoffRecord};
use peer_link::net::runner::describe;
use peer_link::net::{EntropyFactory, Node, NodeConfig, Plan};
use peer_link::supervisor::{LinkStatus, ReconnectPolicy};
use peer_link::{DeviceAddress, DeviceControl, DeviceKind, KeyStore, PeerId, Reason};
use serde::{Deserialize, Serialize};

/// What a node needs from the system; built only when the user enables
/// the feature.
pub struct PeerSetup {
    pub store: Arc<dyn KeyStore>,
    pub devices: Arc<dyn DeviceControl>,
    /// This computer's peer id (from the key store).
    pub id: PeerId,
    /// The name other computers see.
    pub name: String,
    pub entropy: EntropyFactory,
}

pub type SetupFn = dyn Fn() -> Result<PeerSetup, String> + Send + Sync;
pub type DiscoveryFn = dyn Fn() -> Result<Box<dyn Discovery>, String> + Send + Sync;

/// Knobs tests turn; the app uses the defaults.
#[derive(Clone)]
pub struct PanelOptions {
    pub bind: SocketAddr,
    pub timeouts: Timeouts,
    pub policy: ReconnectPolicy,
    pub tick_ms: u64,
    pub refresh_ms: u64,
    /// How often the background thread browses and re-advertises.
    pub sync_ms: u64,
}

impl Default for PanelOptions {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
            timeouts: Timeouts::default(),
            policy: ReconnectPolicy::default(),
            tick_ms: 100,
            refresh_ms: 10_000,
            sync_ms: 1_000,
        }
    }
}

/// The persisted part: only whether the feature is on.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct PanelConfig {
    enabled: bool,
}

/// A computer to pick (one showing a pairing code).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerChoice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerView {
    pub id: String,
    pub name: String,
    /// `online`, `connecting` or `offline`.
    pub state: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionView {
    pub label: String,
    pub computer: String,
    /// `give` or `take`.
    pub plan: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub address: String,
    pub name: String,
    /// `audio`, `hid` or `other`.
    pub kind: &'static str,
    pub here: bool,
    pub location: String,
    pub busy: bool,
    pub actions: Vec<ActionView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityView {
    pub text: String,
    /// `running`, `ok` or `failed`.
    pub state: &'static str,
}

/// A request a peer made with the phone handoff: it took Bluetooth
/// headphones from here or asked for them back (`docs/phone-handoff.md`).
/// One line per request, from the time it starts until it is over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneActivityView {
    /// The request id as hex: the same line keeps it, so a feed can tell
    /// a new line from one it has seen.
    pub id: String,
    pub text: String,
    pub detail: String,
    /// `running`, `ok` or `failed`.
    pub state: &'static str,
}

/// The "Devices" tab.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeersView {
    pub enabled: bool,
    /// The node runs.
    pub ready: bool,
    pub status: String,
    pub this_computer: Option<String>,
    pub pairing_code: Option<String>,
    pub pairing_seconds: u64,
    pub joinable: Vec<ComputerChoice>,
    pub computers: Vec<ComputerView>,
    pub devices: Vec<DeviceView>,
    pub devices_error: Option<String>,
    pub activity: Vec<ActivityView>,
    /// Newest first.
    pub phone_activity: Vec<PhoneActivityView>,
    pub notice: Option<String>,
    pub error: Option<String>,
}

/// What `HID fallback` tells the user when an Apple peripheral does not
/// come over (`docs/m8-spec.md`, section 2.3).
pub const HID_HINT: &str = "It may keep a pairing for one Mac only. Switch it off and on and pair it in System Settings > Bluetooth, or connect it with its cable, then try again.";

fn kind_name(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Audio => "audio",
        DeviceKind::Hid => "hid",
        DeviceKind::Other => "other",
    }
}

fn activity(h: &HandoffRecord, kind: Option<DeviceKind>) -> ActivityView {
    let arrow = match h.role {
        Role::Releaser => format!("{} to {}", h.device_name, h.peer_name),
        Role::Taker => format!("{} from {}", h.device_name, h.peer_name),
    };
    let (text, state) = match &h.state {
        HandoffState::Waiting => (format!("{arrow}: connecting to {}", h.peer_name), "running"),
        HandoffState::Running => (format!("{arrow}: moving"), "running"),
        HandoffState::Failed(why) => (format!("{arrow}: {why}"), "failed"),
        HandoffState::Done(outcome) => {
            let ok = *outcome == Outcome::Moved;
            let mut text = format!("{arrow}: {}", describe(*outcome, h.role));
            let take_failed = matches!(outcome, Outcome::TakeFailed(_) | Outcome::RolledBack);
            if !ok && take_failed && h.role == Role::Taker && kind == Some(DeviceKind::Hid) {
                text = format!("{text}. {HID_HINT}");
            }
            (text, if ok { "ok" } else { "failed" })
        }
    };
    ActivityView { text, state }
}

/// What went wrong when a peer's request failed, for the user.
fn phone_failure(reason: Reason, request: PhoneRequest, peer: &str) -> String {
    let again = format!(" Pick this Mac on the headphones, or switch them off and on, then try again on {peer}.");
    match (reason, request) {
        (Reason::NotHolder, _) => "They were not connected here, so there was nothing to move.".into(),
        (Reason::NotPaired, _) => "They are not paired with this Mac.".into(),
        (Reason::Timeout, PhoneRequest::Release) => "Disconnecting them here did not finish in time.".into(),
        (Reason::Timeout, PhoneRequest::Connect) => format!("Connecting them here did not finish in time.{again}"),
        (Reason::DeviceError, PhoneRequest::Release) => "The Bluetooth call on this Mac failed.".into(),
        (Reason::DeviceError, _) => format!("They did not accept the connection.{again}"),
        (Reason::Busy, _) => "Another move was running.".into(),
        (reason, _) => format!("{reason}."),
    }
}

/// One line about a request a peer made with the phone handoff.
pub fn phone_activity(h: &PhoneHandoffRecord) -> PhoneActivityView {
    let device = h.device_name.as_str();
    let peer = h.peer_name.as_str();
    let (text, detail, state) = match (h.request, h.outcome) {
        (PhoneRequest::Release, None) => (format!("{device} to {peer}: moving"), "This Mac keeps them from connecting here for a while.".into(), "running"),
        (PhoneRequest::Connect, None) => (format!("{device} from {peer}: moving"), "Connecting them here.".into(), "running"),
        (_, Some(PhoneOutcome::MovedToPeer)) => {
            (format!("{device} moved to {peer}"), format!("{peer} took them from there. This Mac kept them from connecting here until then."), "ok")
        }
        (_, Some(PhoneOutcome::Released)) => (
            format!("{device} released for {peer}"),
            format!("This Mac kept them from connecting here for the whole window. {peer} did not say whether they connected there."),
            "ok",
        ),
        (_, Some(PhoneOutcome::Interrupted)) => {
            (format!("{device} no longer kept off this Mac"), format!("A later request ended the hold-off before {peer} said whether it had them."), "ok")
        }
        (PhoneRequest::Connect, Some(PhoneOutcome::BackHere)) => (format!("{device}: back on this Mac"), format!("{peer} asked for them."), "ok"),
        (PhoneRequest::Release, Some(PhoneOutcome::BackHere)) => (format!("{peer} could not take {device}"), "They are connected here again.".into(), "failed"),
        (_, Some(PhoneOutcome::Nowhere)) => (
            format!("{peer} could not take {device}"),
            "Reconnecting them here failed: they may be connected nowhere. Connect them in System Settings > Bluetooth.".into(),
            "failed",
        ),
        (request, Some(PhoneOutcome::Failed(reason))) => {
            let text = match request {
                PhoneRequest::Release => format!("{peer} could not take {device}"),
                PhoneRequest::Connect => format!("{device} did not come back"),
            };
            (text, phone_failure(reason, request, peer), "failed")
        }
    };
    PhoneActivityView { id: h.id.to_hex(), text, detail, state }
}

/// The tab from a node snapshot (pure).
pub fn build_view(enabled: bool, snapshot: Option<&NodeSnapshot>, joinable: Vec<ComputerChoice>, error: Option<String>) -> PeersView {
    let Some(s) = snapshot else {
        let status = if !enabled {
            "Off".into()
        } else if error.is_some() {
            "Not available".into()
        } else {
            "Starting ...".into()
        };
        return PeersView { enabled, status, error, ..PeersView::default() };
    };
    let online: Vec<_> = s.peers.iter().filter(|p| p.link == LinkStatus::Online).collect();
    let computers = s
        .peers
        .iter()
        .map(|p| {
            let (state, detail) = match p.link {
                LinkStatus::Online => ("online", "Connected".to_owned()),
                LinkStatus::Connecting => ("connecting", "Connecting ...".to_owned()),
                LinkStatus::Waiting { .. } => ("connecting", p.last_error.clone().map_or("Waiting to connect".into(), |e| format!("Retrying ({e})"))),
                LinkStatus::Offline => ("offline", "Not found on the network".to_owned()),
            };
            ComputerView { id: p.id.to_hex(), name: p.name.clone(), state, detail }
        })
        .collect();
    let running: Vec<DeviceAddress> = s.handoffs.iter().filter(|h| !h.state.is_over()).map(|h| h.address).collect();
    let devices = s
        .devices
        .iter()
        .map(|d| {
            let busy = running.contains(&d.address);
            let holders: Vec<&str> =
                online.iter().filter(|p| p.devices.get(&d.address).is_some_and(|r| r.connected)).map(|p| p.name.as_str()).collect();
            let location = if busy {
                "Moving ...".to_owned()
            } else if d.connected {
                "Connected here".to_owned()
            } else if !holders.is_empty() {
                format!("On {}", holders.join(", "))
            } else {
                "Not connected".to_owned()
            };
            let mut actions = Vec::new();
            if !busy {
                for p in &online {
                    let there = p.devices.get(&d.address);
                    if d.connected {
                        // Only to a computer that is paired with it, or
                        // has not said yet.
                        if there.is_none_or(|r| r.paired) {
                            actions.push(ActionView { label: format!("Move to {}", p.name), computer: p.id.to_hex(), plan: "give" });
                        }
                    } else if there.is_none_or(|r| r.connected) {
                        actions.push(ActionView { label: format!("Bring here from {}", p.name), computer: p.id.to_hex(), plan: "take" });
                    }
                }
            }
            DeviceView { address: d.address.to_string(), name: d.name.clone(), kind: kind_name(d.kind), here: d.connected, location, busy, actions }
        })
        .collect();
    let kinds: BTreeMap<DeviceAddress, DeviceKind> = s.devices.iter().map(|d| (d.address, d.kind)).collect();
    let activity = s.handoffs.iter().take(5).map(|h| activity(h, kinds.get(&h.address).copied())).collect();
    PeersView {
        enabled,
        ready: true,
        status: format!("Ready as \"{}\"", s.name),
        this_computer: Some(s.name.clone()),
        pairing_code: s.pairing.as_ref().map(|p| p.code.clone()),
        pairing_seconds: s.pairing.as_ref().map_or(0, |p| p.expires_in_ms.div_ceil(1000)),
        joinable,
        computers,
        devices,
        devices_error: s.devices_error.clone(),
        activity,
        // As many as the node keeps: a feed that learns of requests only
        // through the view must not miss one that ended between two reads.
        phone_activity: s.phone_handoffs.iter().take(peer_link::net::node::HISTORY).map(phone_activity).collect(),
        notice: s.notice.clone(),
        error,
    }
}

/// Advertising and browsing `_audiosuite-peer._tcp`.
struct Directory {
    discovery: Box<dyn Discovery>,
    ad: Option<Box<dyn AdvertisementHandle>>,
    advertised_pairing: Option<bool>,
    events: Option<Receiver<BrowseEvent>>,
    found: BTreeMap<String, PeerAnnouncement>,
}

impl Directory {
    fn new(discovery: Box<dyn Discovery>) -> Self {
        let events = discovery.browse(PEER_SERVICE_TYPE).ok();
        Self { discovery, ad: None, advertised_pairing: None, events, found: BTreeMap::new() }
    }

    /// Advertises with `pair=1` while a window is open; re-registers only
    /// on a change.
    fn advertise(&mut self, name: &str, id: PeerId, port: u16, pairing: bool) -> Result<(), String> {
        if self.advertised_pairing == Some(pairing) {
            return Ok(());
        }
        // A failed re-registration must leave nothing recorded, so that the
        // next call retries instead of reporting a withdrawn ad as live.
        self.ad = None;
        self.advertised_pairing = None;
        self.ad = Some(self.discovery.advertise(advertisement(name, id, port, pairing)).map_err(|e| e.to_string())?);
        self.advertised_pairing = Some(pairing);
        Ok(())
    }

    fn pump(&mut self) {
        let Some(events) = &self.events else { return };
        loop {
            match events.try_recv() {
                Ok(BrowseEvent::Resolved(instance)) => {
                    if let Some(a) = parse_announcement(&instance) {
                        self.found.insert(a.instance_name.clone(), a);
                    }
                }
                Ok(BrowseEvent::Removed { instance_name, .. }) => {
                    self.found.remove(&instance_name);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.events = None;
                    break;
                }
            }
        }
    }
}

fn socket_addrs(a: &PeerAnnouncement) -> Vec<SocketAddr> {
    a.addresses.iter().map(|ip| SocketAddr::new(*ip, a.port)).collect()
}

/// What the browsed announcements mean here (pure): the computers showing
/// a code, and where every other computer can be dialed now. A paired Mac
/// that shows a code to pair a third one still gives its address.
fn read_announcements<'a>(found: impl IntoIterator<Item = &'a PeerAnnouncement>, me: PeerId) -> (Vec<ComputerChoice>, BTreeMap<PeerId, Vec<SocketAddr>>) {
    let mut joinable = Vec::new();
    let mut addresses: BTreeMap<PeerId, Vec<SocketAddr>> = BTreeMap::new();
    for a in found.into_iter().filter(|a| a.id != me) {
        if a.pairing {
            joinable.push(ComputerChoice { id: a.id.to_hex(), name: a.instance_name.clone() });
        }
        addresses.entry(a.id).or_default().extend(socket_addrs(a));
    }
    (joinable, addresses)
}

struct Panel {
    enabled: bool,
    node: Option<Node>,
    directory: Option<Directory>,
    /// The computers showing a code, as of the last sync.
    joinable: Vec<ComputerChoice>,
    /// Dropping it stops the background sync thread.
    sync_stop: Option<Sender<()>>,
    error: Option<String>,
    /// The last advertising failure (cleared when it works again).
    discovery_error: Option<String>,
}

impl Panel {
    fn error(&self) -> Option<String> {
        self.error.clone().or_else(|| self.discovery_error.clone())
    }
}

/// Browses, feeds addresses to the node and keeps the advertisement in
/// step with the pairing window.
fn sync_panel(panel: &Mutex<Panel>) {
    let mut panel = panel.lock().unwrap_or_else(|e| e.into_inner());
    let panel = &mut *panel;
    let Some(node) = panel.node.clone() else { return };
    let snapshot = node.snapshot();
    let Some(directory) = panel.directory.as_mut() else { return };
    directory.pump();
    panel.discovery_error = directory.advertise(&snapshot.name, snapshot.id, snapshot.port, snapshot.pairing.is_some()).err();
    let (joinable, mut addresses) = read_announcements(directory.found.values(), snapshot.id);
    panel.joinable = joinable;
    // Only what is seen: a peer Bonjour does not show keeps the
    // addresses it was paired or last seen at.
    for p in &snapshot.peers {
        if let Some(found) = addresses.remove(&p.id) {
            node.set_addresses(p.id, found);
        }
    }
}

/// Syncs right away and then every `every` until `stop` is dropped or
/// the node or the panel is gone.
fn sync_loop(panel: Weak<Mutex<Panel>>, node: Node, stop: Receiver<()>, every: Duration) {
    loop {
        if node.is_stopped() {
            return;
        }
        let Some(panel) = panel.upgrade() else { return };
        sync_panel(&panel);
        drop(panel);
        match stop.recv_timeout(every) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The tab's state; clones share it.
#[derive(Clone)]
pub struct PeerPanel {
    panel: Arc<Mutex<Panel>>,
    /// Serializes enable/disable (they run off the panel lock).
    switch: Arc<Mutex<()>>,
    setup: Arc<SetupFn>,
    discovery: Arc<DiscoveryFn>,
    config_path: Option<PathBuf>,
    options: PanelOptions,
}

impl PeerPanel {
    /// `config_path`: where the on/off switch is saved (`None`: not saved).
    pub fn new(config_path: Option<PathBuf>, setup: Arc<SetupFn>, discovery: Arc<DiscoveryFn>, options: PanelOptions) -> Self {
        let enabled = config_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str::<PanelConfig>(&text).ok())
            .is_some_and(|c| c.enabled);
        let panel = Panel { enabled, node: None, directory: None, joinable: Vec::new(), sync_stop: None, error: None, discovery_error: None };
        Self { panel: Arc::new(Mutex::new(panel)), switch: Arc::new(Mutex::new(())), setup, discovery, config_path, options }
    }

    /// `peer-link.json` next to the desktop settings file.
    pub fn config_path_near(settings_path: &std::path::Path) -> PathBuf {
        settings_path.with_file_name("peer-link.json")
    }

    fn lock(&self) -> MutexGuard<'_, Panel> {
        self.panel.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn node(&self) -> Result<Node, String> {
        self.lock().node.clone().ok_or_else(|| "Handoff between Macs is off".to_owned())
    }

    pub fn is_enabled(&self) -> bool {
        self.lock().enabled
    }

    /// Starts the node when the saved switch is on (at app start, off the
    /// main thread: it reads the keychain).
    pub fn start_if_enabled(&self) {
        if self.is_enabled() {
            let _ = self.set_enabled(true);
        }
    }

    fn save(&self, enabled: bool) -> Result<(), String> {
        let Some(path) = &self.config_path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&PanelConfig { enabled }).map_err(|e| e.to_string())?;
        fs::write(path, text).map_err(|e| format!("saving the handoff setting: {e}"))
    }

    /// Turns the feature on or off (and remembers it).
    pub fn set_enabled(&self, enabled: bool) -> Result<PeersView, String> {
        let _switch = self.switch.lock().unwrap_or_else(|e| e.into_inner());
        self.lock().enabled = enabled;
        let saved = self.save(enabled);
        if enabled {
            if self.lock().node.is_none() {
                let started = self.start_node();
                let mut panel = self.lock();
                match started {
                    Ok((node, directory)) => {
                        let has_directory = directory.is_some();
                        panel.node = Some(node.clone());
                        panel.directory = directory;
                        panel.error = None;
                        if has_directory {
                            match self.spawn_sync(node.clone()) {
                                Ok(stop) => panel.sync_stop = Some(stop),
                                Err(e) => panel.error = Some(e),
                            }
                        }
                    }
                    Err(e) => panel.error = Some(e),
                }
            }
        } else {
            self.stop_node();
            self.lock().error = None;
        }
        saved?;
        Ok(self.view())
    }

    /// The background thread that browses and advertises while `node`
    /// runs (the window may stay closed).
    fn spawn_sync(&self, node: Node) -> Result<Sender<()>, String> {
        let (stop, stopped) = channel();
        let panel = Arc::downgrade(&self.panel);
        let every = Duration::from_millis(self.options.sync_ms.max(1));
        std::thread::Builder::new()
            .name("peer-link directory".into())
            .spawn(move || sync_loop(panel, node, stopped, every))
            .map_err(|e| format!("starting discovery: {e}"))?;
        Ok(stop)
    }

    /// Stops the node, the sync thread and the advertisement.
    fn stop_node(&self) {
        let (node, directory, stop) = {
            let mut panel = self.lock();
            panel.joinable.clear();
            panel.discovery_error = None;
            (panel.node.take(), panel.directory.take(), panel.sync_stop.take())
        };
        drop(stop);
        if let Some(node) = node {
            node.shutdown();
        }
        drop(directory);
    }

    fn start_node(&self) -> Result<(Node, Option<Directory>), String> {
        let setup = (self.setup)()?;
        let listener = TcpListener::bind(self.options.bind)
            .or_else(|_| TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.options.bind.port())))
            .map_err(|e| format!("listen: {e}"))?;
        let mut cfg = NodeConfig::new(setup.store, setup.devices, LocalPeer::new(setup.id, setup.name), setup.entropy);
        cfg.timeouts = self.options.timeouts;
        cfg.policy = self.options.policy;
        cfg.tick_ms = self.options.tick_ms;
        cfg.refresh_ms = self.options.refresh_ms;
        let node = Node::start(cfg, listener)?;
        // Without discovery the node still works with addresses it learns
        // from pairing and from peers that dial in.
        let directory = (self.discovery)().ok().map(Directory::new);
        Ok((node, directory))
    }

    /// A sync now, besides the background one (the pairing window just
    /// changed, or a join needs the latest announcements).
    fn sync(&self) {
        sync_panel(&self.panel);
    }

    /// The tab as it is now; reading it changes nothing (the background
    /// thread keeps discovery going).
    pub fn view(&self) -> PeersView {
        let panel = self.lock();
        let snapshot = panel.node.as_ref().map(Node::snapshot);
        build_view(panel.enabled, snapshot.as_ref(), panel.joinable.clone(), panel.error())
    }

    /// Shows a one-time code here (and advertises `pair=1` at once).
    pub fn start_pairing(&self) -> Result<PeersView, String> {
        self.node()?.open_pairing();
        self.sync();
        Ok(self.view())
    }

    pub fn cancel_pairing(&self) -> Result<PeersView, String> {
        self.node()?.close_pairing();
        self.sync();
        Ok(self.view())
    }

    /// Pairs with the computer showing `code` (`computer`: its id when
    /// several show one).
    pub fn join(&self, code: &str, computer: Option<&str>) -> Result<PeersView, String> {
        let node = self.node()?;
        self.sync();
        let open: Vec<PeerAnnouncement> = {
            let panel = self.lock();
            let found: Vec<PeerAnnouncement> = panel.directory.as_ref().map(|d| d.found.values().cloned().collect()).unwrap_or_default();
            found.into_iter().filter(|a| a.pairing && a.id != node.id()).filter(|a| computer.is_none_or(|c| a.id.to_hex() == c)).collect()
        };
        let target = match open.as_slice() {
            [one] => one.clone(),
            [] => return Err("No Mac is showing a pairing code. Choose \"Pair a Mac or iPhone\" on the other Mac first.".into()),
            _ => return Err("Several Macs show a code; pick one.".into()),
        };
        node.pair_with(&socket_addrs(&target), code)?;
        Ok(self.view())
    }

    /// Starts a move: `plan` is `give` (to `computer`) or `take` (from it).
    pub fn move_device(&self, address: &str, computer: &str, plan: &str) -> Result<PeersView, String> {
        let node = self.node()?;
        let address: DeviceAddress = address.parse().map_err(|_| format!("bad device address \"{address}\""))?;
        let peer = PeerId::from_hex(computer).map_err(|e| e.to_string())?;
        let plan = match plan {
            "give" => Plan::Give,
            "take" => Plan::Take,
            other => return Err(format!("unknown move \"{other}\"")),
        };
        node.start_handoff(peer, address, plan)?;
        Ok(self.view())
    }

    pub fn forget(&self, computer: &str) -> Result<PeersView, String> {
        let peer = PeerId::from_hex(computer).map_err(|e| e.to_string())?;
        self.node()?.forget(peer)?;
        Ok(self.view())
    }

    /// Reads the Bluetooth device list now (blocks on the radio).
    pub fn refresh(&self) -> Result<PeersView, String> {
        self.node()?.refresh_devices();
        Ok(self.view())
    }

    /// Stops the node (app exit); the saved switch is kept.
    pub fn shutdown(&self) {
        self.stop_node();
    }
}

/// The real backends: the login keychain and IOBluetooth. With `dry_run`
/// device writes are only logged (`AUDIO_SUITE_PEER_DRY_RUN=1`): no
/// device is disconnected or connected.
#[cfg(target_os = "macos")]
pub fn system_setup(dry_run: bool) -> Result<PeerSetup, String> {
    use peer_link::device::DryRunDevices;
    use peer_link::macos::{IoBluetoothControl, KeychainStore};
    use peer_link::net::BoxedEntropy;
    use peer_link::store::local_id_or_create;
    use peer_link::OsEntropy;

    let store: Arc<dyn KeyStore> = Arc::new(KeychainStore::system());
    let id = local_id_or_create(store.as_ref(), &mut OsEntropy).map_err(|e| format!("keychain: {e}"))?;
    let devices: Arc<dyn DeviceControl> =
        if dry_run { Arc::new(DryRunDevices::new(IoBluetoothControl::system())) } else { Arc::new(IoBluetoothControl::system()) };
    let entropy: EntropyFactory = Arc::new(|| Box::new(OsEntropy) as BoxedEntropy);
    Ok(PeerSetup { store, devices, id, name: crate::identity::device_name(), entropy })
}

#[cfg(not(target_os = "macos"))]
pub fn system_setup(_dry_run: bool) -> Result<PeerSetup, String> {
    Err("Handoff between computers is macOS-only for now".into())
}

/// The panel with the real keychain, IOBluetooth and Bonjour, its switch
/// saved next to `settings_path` (`None`: not saved). Nothing starts here;
/// call [`PeerPanel::start_if_enabled`] off the main thread.
/// `AUDIO_SUITE_PEER_DRY_RUN=1` keeps every device where it is (writes are
/// only logged), for trying the protocol between two Macs safely.
pub fn system_panel(settings_path: Option<&std::path::Path>) -> PeerPanel {
    let dry_run = std::env::var_os("AUDIO_SUITE_PEER_DRY_RUN").is_some_and(|v| v == "1");
    let setup: Arc<SetupFn> = Arc::new(move || system_setup(dry_run));
    let discovery: Arc<DiscoveryFn> = Arc::new(system_discovery);
    let config = settings_path.map(PeerPanel::config_path_near);
    PeerPanel::new(config, setup, discovery, PanelOptions::default())
}

/// Bonjour through the `discovery` crate.
pub fn system_discovery() -> Result<Box<dyn Discovery>, String> {
    discovery::MdnsDiscovery::new().map(|d| Box::new(d) as Box<dyn Discovery>).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
