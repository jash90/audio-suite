//! The "Devices" tab without the system: fake devices, in-memory keys, a
//! fake Bonjour shared by two panels on loopback.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use discovery::{Advertisement, DiscoveryError, ServiceInstance};
use peer_link::device::FakeDevices;
use peer_link::entropy::TestEntropy;
use peer_link::handoff::phone;
use peer_link::net::node::{PairingStatus, PeerStatus, PhoneHandoffRecord, RemoteDevice};
use peer_link::net::BoxedEntropy;
use peer_link::{DeviceInfo, HandoffId, MemoryKeyStore, Reason};

use super::*;

const KB: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x01]);
const PHONES: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
const LOW: PeerId = PeerId([0x10; 16]);
const HIGH: PeerId = PeerId([0xf0; 16]);

fn keyboard(connected: bool) -> DeviceInfo {
    DeviceInfo { address: KB, name: "Test Keyboard".into(), kind: DeviceKind::Hid, paired: true, connected }
}

fn headphones(connected: bool) -> DeviceInfo {
    DeviceInfo { address: PHONES, name: "Test Headphones".into(), kind: DeviceKind::Audio, paired: true, connected }
}

// ---- build_view ----------------------------------------------------------

fn peer(id: PeerId, name: &str, link: LinkStatus, devices: &[(DeviceAddress, bool, bool)]) -> PeerStatus {
    PeerStatus {
        id,
        name: name.into(),
        link,
        devices: devices.iter().map(|&(a, paired, connected)| (a, RemoteDevice { paired, connected })).collect(),
        last_error: None,
    }
}

fn snapshot(peers: Vec<PeerStatus>, devices: Vec<DeviceInfo>, handoffs: Vec<HandoffRecord>) -> NodeSnapshot {
    NodeSnapshot { id: LOW, name: "Laptop".into(), port: 1, pairing: None, peers, devices, devices_error: None, handoffs, phone_handoffs: vec![], notice: None }
}

fn record(address: DeviceAddress, name: &str, role: Role, state: HandoffState) -> HandoffRecord {
    HandoffRecord { id: HandoffId([1; 16]), peer: HIGH, peer_name: "Desk".into(), address, device_name: name.into(), role, local: true, state }
}

#[test]
fn view_without_a_node_says_why() {
    let off = build_view(false, None, vec![], None);
    assert_eq!((off.enabled, off.ready, off.status.as_str()), (false, false, "Off"));
    assert_eq!(build_view(true, None, vec![], None).status, "Starting ...");
    let failed = build_view(true, None, vec![], Some("keychain: denied".into()));
    assert_eq!((failed.status.as_str(), failed.error.as_deref()), ("Not available", Some("keychain: denied")));
}

#[test]
fn devices_here_move_to_online_computers_and_devices_there_come_here() {
    let s = snapshot(
        vec![
            peer(HIGH, "Desk", LinkStatus::Online, &[(KB, true, false), (PHONES, true, true)]),
            peer(PeerId([0x20; 16]), "Studio", LinkStatus::Offline, &[]),
        ],
        vec![keyboard(true), headphones(false)],
        vec![],
    );
    let v = build_view(true, Some(&s), vec![], None);
    assert!(v.ready);
    assert_eq!(v.this_computer.as_deref(), Some("Laptop"));
    assert_eq!(v.computers.iter().map(|c| (c.name.as_str(), c.state)).collect::<Vec<_>>(), vec![("Desk", "online"), ("Studio", "offline")]);

    let kb = &v.devices[0];
    assert_eq!((kb.name.as_str(), kb.kind, kb.here, kb.location.as_str()), ("Test Keyboard", "hid", true, "Connected here"));
    assert_eq!(kb.actions, vec![ActionView { label: "Move to Desk".into(), computer: HIGH.to_hex(), plan: "give" }]);

    let phones = &v.devices[1];
    assert_eq!((phones.address.as_str(), phones.location.as_str()), ("00:00:5e:00:53:02", "On Desk"));
    assert_eq!(phones.actions, vec![ActionView { label: "Bring here from Desk".into(), computer: HIGH.to_hex(), plan: "take" }]);
}

#[test]
fn no_actions_toward_computers_that_cannot_take_or_do_not_have_it() {
    let s = snapshot(
        vec![peer(HIGH, "Desk", LinkStatus::Online, &[(KB, false, false), (PHONES, true, false)])],
        vec![keyboard(true), headphones(false)],
        vec![],
    );
    let v = build_view(true, Some(&s), vec![], None);
    assert!(v.devices[0].actions.is_empty(), "Desk is not paired with the keyboard");
    assert!(v.devices[1].actions.is_empty(), "Desk does not have the headphones");
    assert_eq!(v.devices[1].location, "Not connected");
    // Not asked yet: offer it and let the peer refuse if it must.
    let unknown = snapshot(vec![peer(HIGH, "Desk", LinkStatus::Online, &[])], vec![headphones(false)], vec![]);
    assert_eq!(build_view(true, Some(&unknown), vec![], None).devices[0].actions[0].plan, "take");
}

#[test]
fn a_device_being_moved_has_no_actions_and_activity_reports_it() {
    let s = snapshot(
        vec![peer(HIGH, "Desk", LinkStatus::Online, &[])],
        vec![keyboard(true)],
        vec![record(KB, "Test Keyboard", Role::Releaser, HandoffState::Running)],
    );
    let v = build_view(true, Some(&s), vec![], None);
    assert!(v.devices[0].busy && v.devices[0].actions.is_empty());
    assert_eq!(v.devices[0].location, "Moving ...");
    assert_eq!(v.activity[0], ActivityView { text: "Test Keyboard to Desk: moving".into(), state: "running" });
}

#[test]
fn a_keyboard_that_does_not_come_over_gets_the_re_pair_hint() {
    let failed = record(KB, "Test Keyboard", Role::Taker, HandoffState::Done(Outcome::TakeFailed(Reason::DeviceError)));
    let s = snapshot(vec![], vec![keyboard(false)], vec![failed]);
    let v = build_view(true, Some(&s), vec![], None);
    assert_eq!(v.activity[0].state, "failed");
    assert!(v.activity[0].text.starts_with("Test Keyboard from Desk: could not connect here"), "{}", v.activity[0].text);
    assert!(v.activity[0].text.ends_with(HID_HINT));
    // Headphones get no such hint; a success is "ok".
    let phones = record(PHONES, "Test Headphones", Role::Taker, HandoffState::Done(Outcome::TakeFailed(Reason::DeviceError)));
    let ok = record(KB, "Test Keyboard", Role::Releaser, HandoffState::Done(Outcome::Moved));
    let v = build_view(true, Some(&snapshot(vec![], vec![headphones(false), keyboard(false)], vec![phones, ok])), vec![], None);
    assert!(!v.activity[0].text.contains("System Settings"));
    assert_eq!(v.activity[1].state, "ok");
}

#[test]
fn pairing_code_and_link_details_show() {
    let mut s = snapshot(vec![peer(HIGH, "Desk", LinkStatus::Waiting { retry_at: 9 }, &[])], vec![], vec![]);
    s.peers[0].last_error = Some("connection refused".into());
    s.pairing = Some(PairingStatus { code: "123 456".into(), expires_in_ms: 1_500 });
    let v = build_view(true, Some(&s), vec![ComputerChoice { id: "ab".into(), name: "Studio".into() }], None);
    assert_eq!((v.pairing_code.as_deref(), v.pairing_seconds), (Some("123 456"), 2));
    assert_eq!(v.computers[0].detail, "Retrying (connection refused)");
    assert_eq!(v.computers[0].state, "connecting");
    assert_eq!(v.joinable[0].name, "Studio");
}

#[test]
fn view_serializes_in_camel_case() {
    let json = serde_json::to_value(build_view(false, None, vec![], None)).unwrap();
    for key in ["enabled", "ready", "thisComputer", "pairingCode", "pairingSeconds", "devicesError"] {
        assert!(json.get(key).is_some(), "{key}");
    }
}

// ---- the panel -------------------------------------------------------------

/// One fake Bonjour network: what is advertised reaches every browser.
#[derive(Clone, Default)]
struct FakeBonjour {
    inner: Arc<Mutex<BonjourState>>,
    /// A new browser hears of the services already there only after this
    /// (real Bonjour resolves them a while after browsing starts).
    resolve_after: Duration,
}

#[derive(Default)]
struct BonjourState {
    services: BTreeMap<String, ServiceInstance>,
    browsers: Vec<Sender<BrowseEvent>>,
}

impl FakeBonjour {
    fn broadcast(&self, event: BrowseEvent) {
        self.inner.lock().unwrap().browsers.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

struct FakeAd(FakeBonjour, String);

impl AdvertisementHandle for FakeAd {
    fn instance_name(&self) -> &str {
        &self.1
    }
}

impl Drop for FakeAd {
    fn drop(&mut self) {
        let removed = self.0.inner.lock().unwrap().services.remove(&self.1);
        if let Some(s) = removed {
            self.0.broadcast(BrowseEvent::Removed { service_type: s.service_type, instance_name: s.instance_name });
        }
    }
}

impl Discovery for FakeBonjour {
    fn advertise(&self, ad: Advertisement) -> Result<Box<dyn AdvertisementHandle>, DiscoveryError> {
        let instance = ServiceInstance {
            service_type: ad.service_type,
            instance_name: ad.instance_name.clone(),
            host_name: "host.local.".into(),
            addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: ad.port,
            txt: ad.txt,
        };
        self.inner.lock().unwrap().services.insert(ad.instance_name.clone(), instance.clone());
        self.broadcast(BrowseEvent::Resolved(instance));
        Ok(Box::new(FakeAd(self.clone(), ad.instance_name)))
    }

    fn browse(&self, _service_type: &str) -> Result<std::sync::mpsc::Receiver<BrowseEvent>, DiscoveryError> {
        let (tx, rx) = channel();
        let mut state = self.inner.lock().unwrap();
        let known: Vec<ServiceInstance> = state.services.values().cloned().collect();
        state.browsers.push(tx.clone());
        let delay = self.resolve_after;
        let replay = move || {
            std::thread::sleep(delay);
            for s in known {
                let _ = tx.send(BrowseEvent::Resolved(s));
            }
        };
        if delay.is_zero() {
            replay();
        } else {
            std::thread::spawn(replay);
        }
        Ok(rx)
    }
}

fn temp_config(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("peer-panel-{}-{}-{tag}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    dir.join("peer-link.json")
}

fn options() -> PanelOptions {
    PanelOptions {
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        timeouts: Timeouts { ready_ms: 20_000, release_ms: 15_000, await_released_ms: 30_000, acquire_ms: 15_000, await_taken_ms: 30_000, reclaim_ms: 15_000 },
        policy: ReconnectPolicy { first_retry_ms: 50, max_retry_ms: 400, higher_id_grace_ms: 300, ping_interval_ms: 300, dead_after_ms: 3_000 },
        tick_ms: 10,
        refresh_ms: 200,
        sync_ms: 20,
    }
}

struct Mac {
    panel: PeerPanel,
    devices: Arc<FakeDevices>,
    store: Arc<MemoryKeyStore>,
}

fn mac(id: PeerId, name: &'static str, devices: Vec<DeviceInfo>, bonjour: &FakeBonjour, config: Option<PathBuf>) -> Mac {
    mac_with(id, name, Arc::new(FakeDevices::new(devices)), Arc::new(MemoryKeyStore::new()), bonjour, config)
}

/// The same Mac again after the app restarts: its devices and keys.
fn mac_with(id: PeerId, name: &'static str, fake: Arc<FakeDevices>, store: Arc<MemoryKeyStore>, bonjour: &FakeBonjour, config: Option<PathBuf>) -> Mac {
    let shared = fake.clone();
    let kept = store.clone();
    let counter = Arc::new(AtomicU64::new(u64::from(id.0[0]) * 1_000_000));
    let setup: Arc<SetupFn> = Arc::new(move || {
        let counter = Arc::clone(&counter);
        let entropy: EntropyFactory = Arc::new(move || Box::new(TestEntropy::new(counter.fetch_add(1, Ordering::SeqCst))) as BoxedEntropy);
        Ok(PeerSetup { store: store.clone(), devices: shared.clone(), id, name: name.into(), entropy })
    });
    let bonjour = bonjour.clone();
    let discovery: Arc<DiscoveryFn> = Arc::new(move || Ok(Box::new(bonjour.clone()) as Box<dyn Discovery>));
    Mac { panel: PeerPanel::new(config, setup, discovery, options()), devices: fake, store: kept }
}

fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn off_by_default_and_the_switch_is_remembered() {
    let bonjour = FakeBonjour::default();
    let config = temp_config("switch");
    let a = mac(LOW, "Laptop", vec![], &bonjour, Some(config.clone()));
    assert!(!a.panel.is_enabled());
    assert!(a.panel.start_pairing().is_err(), "nothing runs while off");
    let v = a.panel.set_enabled(true).unwrap();
    assert!(v.enabled && v.ready, "{v:?}");
    assert_eq!(v.status, "Ready as \"Laptop\"");

    let again = mac(LOW, "Laptop", vec![], &bonjour, Some(config.clone()));
    assert!(again.panel.is_enabled());
    let v = a.panel.set_enabled(false).unwrap();
    assert!(!v.enabled && !v.ready);
    assert!(!mac(LOW, "Laptop", vec![], &bonjour, Some(config.clone())).panel.is_enabled());
    let _ = fs::remove_dir_all(config.parent().unwrap());
}

#[test]
fn a_setup_failure_shows_in_the_view_and_does_not_panic() {
    let setup: Arc<SetupFn> = Arc::new(|| Err("keychain: user canceled".into()));
    let discovery: Arc<DiscoveryFn> = Arc::new(|| Err("no bonjour".into()));
    let panel = PeerPanel::new(None, setup, discovery, options());
    let v = panel.set_enabled(true).unwrap();
    assert_eq!((v.enabled, v.ready, v.status.as_str()), (true, false, "Not available"));
    assert_eq!(v.error.as_deref(), Some("keychain: user canceled"));
}

#[test]
fn two_macs_pair_by_code_and_move_headphones_from_the_window() {
    let bonjour = FakeBonjour::default();
    let a = mac(LOW, "Laptop", vec![headphones(false), keyboard(false)], &bonjour, None);
    let b = mac(HIGH, "Desk", vec![headphones(true), keyboard(false)], &bonjour, None);
    a.panel.set_enabled(true).unwrap();
    b.panel.set_enabled(true).unwrap();

    // Desk shows a code; Laptop sees Desk offering one and types it.
    let code = b.panel.start_pairing().unwrap().pairing_code.unwrap();
    eventually("Laptop sees Desk pairing", || a.panel.view().joinable.iter().any(|c| c.name == "Desk"));
    let wrong = if code == "111 111" { "222 222" } else { "111 111" };
    assert!(a.panel.join(wrong, None).is_err());
    assert!(a.panel.join(&code, None).is_err(), "the code is used up by the failed attempt");
    let code = b.panel.start_pairing().unwrap().pairing_code.unwrap();
    eventually("Laptop sees the new code", || !a.panel.view().joinable.is_empty());
    let v = a.panel.join(&code, None).unwrap();
    assert_eq!(v.notice.as_deref(), Some("Paired with Desk"));
    eventually("Desk lists Laptop online", || b.panel.view().computers.iter().any(|c| c.name == "Laptop" && c.state == "online"));
    eventually("Desk stops offering a code", || a.panel.view().joinable.is_empty());

    // Laptop's window offers to bring the headphones from Desk.
    let mut action = None;
    eventually("Laptop offers the move", || {
        let v = a.panel.view();
        action = v.devices.iter().find(|d| d.name == "Test Headphones").and_then(|d| d.actions.first().cloned());
        action.as_ref().is_some_and(|act| act.plan == "take")
    });
    let action = action.unwrap();
    assert_eq!(action.label, "Bring here from Desk");
    a.panel.move_device("00:00:5e:00:53:02", &action.computer, action.plan).unwrap();
    eventually("moved", || a.panel.view().activity.first().is_some_and(|x| x.state == "ok"));
    assert!(a.devices.is_connected(PHONES) && !b.devices.is_connected(PHONES));
    eventually("Desk reports it", || b.panel.view().activity.first().is_some_and(|x| x.state == "ok" && x.text.contains("to Laptop")));

    // Desk restarts the feature: Laptop finds it again through Bonjour.
    b.panel.set_enabled(false).unwrap();
    eventually("Laptop sees Desk go", || a.panel.view().computers[0].state != "online");
    b.panel.set_enabled(true).unwrap();
    eventually("back online", || a.panel.view().computers[0].state == "online" && b.panel.view().computers[0].state == "online");

    // Desk forgets Laptop.
    let v = b.panel.forget(&LOW.to_hex()).unwrap();
    assert!(v.computers.is_empty());
    a.panel.shutdown();
    b.panel.shutdown();
}

#[test]
fn bad_input_is_refused() {
    let bonjour = FakeBonjour::default();
    let a = mac(LOW, "Laptop", vec![keyboard(false)], &bonjour, None);
    assert!(a.panel.move_device("00:00:5e:00:53:01", &HIGH.to_hex(), "give").is_err(), "off");
    a.panel.set_enabled(true).unwrap();
    assert!(a.panel.move_device("not an address", &HIGH.to_hex(), "give").is_err());
    assert!(a.panel.move_device("00:00:5e:00:53:01", "zz", "give").is_err());
    assert!(a.panel.move_device("00:00:5e:00:53:01", &HIGH.to_hex(), "swap").is_err());
    assert!(a.panel.move_device("00:00:5e:00:53:01", &HIGH.to_hex(), "take").unwrap_err().contains("not paired"));
    assert!(a.panel.join("123456", None).unwrap_err().contains("No Mac is showing"));
    assert!(a.panel.join("12", None).is_err());
    a.panel.shutdown();
}

/// The link to `peer` as the node has it, without going through the
/// window (nothing here runs a sync).
fn node_online(m: &Mac, peer: PeerId) -> bool {
    let node = m.panel.lock().node.clone();
    node.is_some_and(|n| n.snapshot().peers.iter().any(|p| p.id == peer && p.link == LinkStatus::Online))
}

fn advertised(bonjour: &FakeBonjour, name: &str) -> Option<bool> {
    let state = bonjour.inner.lock().unwrap();
    state.services.get(name).map(|s| s.txt.iter().any(|(k, v)| k == "pair" && v == "1"))
}

#[test]
fn paired_macs_reconnect_in_the_background_after_an_app_restart() {
    let bonjour = FakeBonjour::default();
    let config = temp_config("restart");
    let a = mac(LOW, "Laptop", vec![], &bonjour, None);
    let b = mac(HIGH, "Desk", vec![], &bonjour, Some(config.clone()));
    a.panel.set_enabled(true).unwrap();
    b.panel.set_enabled(true).unwrap();
    let code = b.panel.start_pairing().unwrap().pairing_code.unwrap();
    eventually("Laptop sees Desk pairing", || !a.panel.view().joinable.is_empty());
    a.panel.join(&code, None).unwrap();
    eventually("paired and online", || node_online(&a, HIGH) && node_online(&b, LOW));

    // Desk's app quits and starts again at login: a new port, the saved
    // switch on, and nobody opens the window on either Mac.
    b.panel.shutdown();
    eventually("Laptop sees Desk go", || !node_online(&a, HIGH));
    let slow = FakeBonjour { resolve_after: Duration::from_millis(100), ..bonjour.clone() };
    let b2 = mac_with(HIGH, "Desk", b.devices.clone(), b.store.clone(), &slow, Some(config.clone()));
    b2.panel.start_if_enabled();
    eventually("back online with the windows closed", || node_online(&a, HIGH) && node_online(&b2, LOW));
    a.panel.shutdown();
    b2.panel.shutdown();
    let _ = fs::remove_dir_all(config.parent().unwrap());
}

#[test]
fn the_advertisement_follows_the_pairing_window_and_goes_with_the_switch() {
    let bonjour = FakeBonjour::default();
    let b = mac(HIGH, "Desk", vec![], &bonjour, None);
    b.panel.set_enabled(true).unwrap();
    eventually("advertised", || advertised(&bonjour, "Desk") == Some(false));
    b.panel.start_pairing().unwrap();
    assert_eq!(advertised(&bonjour, "Desk"), Some(true), "pair=1 goes out with the code");
    b.panel.cancel_pairing().unwrap();
    assert_eq!(advertised(&bonjour, "Desk"), Some(false));
    // The code also stops being offered when a window ends on its own.
    b.panel.start_pairing().unwrap();
    b.panel.lock().node.clone().unwrap().close_pairing();
    eventually("pair=1 withdrawn in the background", || advertised(&bonjour, "Desk") == Some(false));

    b.panel.set_enabled(false).unwrap();
    assert_eq!(advertised(&bonjour, "Desk"), None);
    // Several sync periods later the stopped thread has not put it back.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(advertised(&bonjour, "Desk"), None);
    assert!(b.panel.view().joinable.is_empty());
}

fn announcement(name: &str, id: PeerId, port: u16, pairing: bool) -> PeerAnnouncement {
    PeerAnnouncement { instance_name: name.into(), id, version: 1, pairing, addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)], port }
}

#[test]
fn a_paired_mac_showing_a_code_still_gives_its_address() {
    let me = PeerId([0x01; 16]);
    let found = [
        announcement("Desk", HIGH, 7001, true),
        announcement("Laptop", LOW, 7002, false),
        announcement("This Mac", me, 7003, true),
    ];
    let (joinable, addresses) = read_announcements(&found, me);
    assert_eq!(joinable, vec![ComputerChoice { id: HIGH.to_hex(), name: "Desk".into() }]);
    assert_eq!(addresses[&HIGH], vec![SocketAddr::from(([127, 0, 0, 1], 7001))]);
    assert_eq!(addresses[&LOW], vec![SocketAddr::from(([127, 0, 0, 1], 7002))]);
    assert!(!addresses.contains_key(&me));
}

/// Bonjour that refuses to register while `fail` is set.
struct FlakyBonjour {
    inner: FakeBonjour,
    fail: Arc<std::sync::atomic::AtomicBool>,
}

impl Discovery for FlakyBonjour {
    fn advertise(&self, ad: Advertisement) -> Result<Box<dyn AdvertisementHandle>, DiscoveryError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(DiscoveryError::Backend("registration refused".into()));
        }
        self.inner.advertise(ad)
    }

    fn browse(&self, service_type: &str) -> Result<std::sync::mpsc::Receiver<BrowseEvent>, DiscoveryError> {
        self.inner.browse(service_type)
    }
}

#[test]
fn a_failed_re_advertise_is_reported_again_and_retried() {
    let bonjour = FakeBonjour::default();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut directory = Directory::new(Box::new(FlakyBonjour { inner: bonjour.clone(), fail: fail.clone() }));
    directory.advertise("Desk", HIGH, 4000, false).unwrap();
    assert_eq!(advertised(&bonjour, "Desk"), Some(false));

    // The pairing flag changes, the re-registration fails, and the old ad is gone.
    fail.store(true, Ordering::SeqCst);
    assert!(directory.advertise("Desk", HIGH, 4000, true).is_err());
    assert_eq!(advertised(&bonjour, "Desk"), None);
    // The flag returns to the old value: still not advertised, so still an error.
    assert!(directory.advertise("Desk", HIGH, 4000, false).is_err(), "must not report Ok while nothing is advertised");

    fail.store(false, Ordering::SeqCst);
    directory.advertise("Desk", HIGH, 4000, false).unwrap();
    assert_eq!(advertised(&bonjour, "Desk"), Some(false));
}

// ---- phone handoff -------------------------------------------------------

const PHONE: PeerId = PeerId([0x30; 16]);

fn phone_record(id: u8, request: phone::Request, outcome: Option<phone::Outcome>) -> PhoneHandoffRecord {
    PhoneHandoffRecord { id: HandoffId([id; 16]), peer: PHONE, peer_name: "iPhone".into(), device_name: "Test Headphones".into(), request, outcome }
}

fn phone_view(records: Vec<PhoneHandoffRecord>) -> Vec<PhoneActivityView> {
    let mut s = snapshot(vec![], vec![headphones(false)], vec![]);
    s.phone_handoffs = records;
    build_view(true, Some(&s), vec![], None).phone_activity
}

#[test]
fn phone_handoffs_get_one_line_each_from_start_to_end() {
    let v = phone_view(vec![phone_record(1, phone::Request::Release, None), phone_record(2, phone::Request::Connect, None)]);
    assert_eq!(v[0], PhoneActivityView { id: "01".repeat(16), text: "Test Headphones to iPhone: moving".into(), detail: "This Mac keeps them from connecting here for a while.".into(), state: "running" });
    assert_eq!((v[1].text.as_str(), v[1].state), ("Test Headphones from iPhone: moving", "running"));
    // The id survives a round trip through the view, without an address.
    assert!(!v[0].id.contains(':'));
}

#[test]
fn phone_handoff_ends_are_reported_honestly() {
    let ends = [
        (phone::Request::Release, phone::Outcome::MovedToPeer, "Test Headphones moved to iPhone", "ok"),
        (phone::Request::Release, phone::Outcome::Released, "Test Headphones released for iPhone", "ok"),
        (phone::Request::Release, phone::Outcome::Interrupted, "Test Headphones no longer kept off this Mac", "ok"),
        (phone::Request::Connect, phone::Outcome::BackHere, "Test Headphones: back on this Mac", "ok"),
        (phone::Request::Release, phone::Outcome::BackHere, "iPhone could not take Test Headphones", "failed"),
        (phone::Request::Release, phone::Outcome::Nowhere, "iPhone could not take Test Headphones", "failed"),
        (phone::Request::Release, phone::Outcome::Failed(Reason::NotHolder), "iPhone could not take Test Headphones", "failed"),
        (phone::Request::Connect, phone::Outcome::Failed(Reason::NotPaired), "Test Headphones did not come back", "failed"),
    ];
    for (request, outcome, text, state) in ends {
        let v = phone_view(vec![phone_record(3, request, Some(outcome))]);
        assert_eq!((v[0].text.as_str(), v[0].state), (text, state), "{outcome:?}");
    }
    // What to do about it.
    let nowhere = phone_view(vec![phone_record(3, phone::Request::Release, Some(phone::Outcome::Nowhere))]);
    assert!(nowhere[0].detail.contains("System Settings > Bluetooth"));
    let refused = phone_view(vec![phone_record(3, phone::Request::Connect, Some(phone::Outcome::Failed(Reason::DeviceError)))]);
    assert!(refused[0].detail.contains("switch them off and on, then try again on iPhone"));
    assert!(refused[0].detail.contains("did not accept the connection"));
    let not_here = phone_view(vec![phone_record(3, phone::Request::Release, Some(phone::Outcome::Failed(Reason::NotHolder)))]);
    assert_eq!(not_here[0].detail, "They were not connected here, so there was nothing to move.");
}

#[test]
fn the_whole_history_of_phone_lines_is_shown() {
    // The node keeps `HISTORY` records; the view shows all of them, so
    // that a feed which learns of requests only through the view does not
    // miss one that ended between two reads.
    // Newest first, as the node lists them: what falls off is the oldest.
    let records = (1..=30).rev().map(|i| phone_record(i, phone::Request::Release, Some(phone::Outcome::MovedToPeer))).collect();
    let view = phone_view(records);
    assert_eq!(view.len(), peer_link::net::node::HISTORY);
    assert_eq!(view.first().unwrap().id, "1e".repeat(16), "newest first");
    assert_eq!(view.last().unwrap().id, "0b".repeat(16), "the eleventh oldest of thirty");
}

#[test]
fn six_requests_ending_between_two_reads_are_all_in_the_next_view() {
    // Six requests run at one read, and have all ended at the next: the
    // oldest must still be there, with its end.
    let running = phone_view((1..=6).rev().map(|i| phone_record(i, phone::Request::Release, None)).collect());
    assert!(running.iter().all(|l| l.state == "running" && l.text.ends_with("moving")));
    let ended = phone_view((1..=6).rev().map(|i| phone_record(i, phone::Request::Release, Some(phone::Outcome::MovedToPeer))).collect());
    assert_eq!(ended.len(), 6);
    assert_eq!(ended.last().unwrap().id, "01".repeat(16));
    assert_eq!(ended.last().unwrap().text, "Test Headphones moved to iPhone");
}
