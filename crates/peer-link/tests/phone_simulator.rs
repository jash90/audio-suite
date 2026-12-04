//! A "phone" for trying the Mac side of the phone handoff by hand
//! (`docs/phone-handoff.md`, `docs/reports/m8-phone-handoff-report.md`).
//! It pairs with a Mac's peer-link node over TCP and speaks the version 2
//! messages the iPhone app will speak: list the Mac's devices, release one
//! to the phone, report the outcome, ask for it back.
//!
//! Nothing here runs in CI: the test is ignored, needs a running node, and
//! unless that node runs with `--dry-run` it moves real Bluetooth devices.
//!
//! ```text
//! PHONE_SIM_DIR=/private/dir PHONE_SIM_ADDRESS=127.0.0.1:PORT PHONE_SIM_CODE=123456 \
//!   cargo test -p peer-link --features net,os-rng --test phone_simulator -- --ignored --nocapture
//! PHONE_SIM_DIR=/private/dir PHONE_SIM_ADDRESS=127.0.0.1:PORT PHONE_SIM_RELEASE=<device id> \
//!   cargo test -p peer-link --features net,os-rng --test phone_simulator -- --ignored --nocapture
//! ```
//!
//! `PHONE_SIM_DIR` keeps this phone's identity and pairing keys in plain
//! files (mode 0600): use a private directory and delete it afterwards.
//! With `PHONE_SIM_CODE` the simulator pairs (the Mac shows the code) and
//! stops. Otherwise it opens a session as the paired phone, lists the
//! devices and does what these say (with none of them it only lists and
//! listens): `PHONE_SIM_RELEASE` or
//! `PHONE_SIM_CONNECT` (a device id from the list), `PHONE_SIM_REPORT=got`
//! or `gave-up` (`PHONE_SIM_REPORT_AFTER_MS`, default 5000) after a
//! release, `PHONE_SIM_PEER` (a computer's id) when several are paired,
//! `PHONE_SIM_SECONDS` (default 40) how long to listen.
//! `PHONE_SIM_REPORT_FOR=<request id>` with `PHONE_SIM_RELEASE=<device>`
//! and `PHONE_SIM_REPORT` only reports on a release that another run of
//! the simulator started (the id is printed with its events). Only names
//! and opaque ids are printed, never an address.
//!
//! While the simulator waits before a report it answers nothing, and the
//! Mac drops a link that stays silent for 15 s: keep
//! `PHONE_SIM_REPORT_AFTER_MS` below 10 000.
#![cfg(all(feature = "net", feature = "os-rng"))]

use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{Duration, Instant};

use peer_link::connection::LocalPeer;
use peer_link::net::{BoxedEntropy, Link};
use peer_link::pairing::OneTimeCode;
use peer_link::store::{local_id_or_create, StoreError};
use peer_link::{DeviceEvent, DeviceId, Entropy, HandoffId, KeyStore, Message, Mode, OsEntropy, PeerId, PeerRecord};

/// This phone's identity and its paired computers, one file each.
struct FileStore(PathBuf);

fn read(name: &std::path::Path) -> Result<Vec<u8>, StoreError> {
    fs::read(name).map_err(|e| StoreError(e.to_string()))
}

/// Writes a secret with owner-only permissions.
fn private_write(name: &std::path::Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = options.open(name).map_err(|e| StoreError(e.to_string()))?;
    out.write_all(bytes).map_err(|e| StoreError(e.to_string()))
}

impl FileStore {
    fn path(&self, name: String) -> std::path::PathBuf {
        self.0.join(name)
    }
}

impl KeyStore for FileStore {
    fn local_id(&self) -> Result<Option<PeerId>, StoreError> {
        Ok(fs::read_to_string(self.path("identity".into())).ok().and_then(|text| PeerId::from_hex(text.trim()).ok()))
    }

    fn set_local_id(&self, id: PeerId) -> Result<(), StoreError> {
        fs::create_dir_all(&self.0).map_err(|e| StoreError(e.to_string()))?;
        private_write(&self.path("identity".into()), id.to_hex().as_bytes())
    }

    fn peers(&self) -> Result<Vec<PeerRecord>, StoreError> {
        let Ok(entries) = fs::read_dir(&self.0) else { return Ok(vec![]) };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("peer-") {
                if let Ok(record) = PeerRecord::from_bytes(&read(&entry.path())?) {
                    out.push(record);
                }
            }
        }
        Ok(out)
    }

    fn peer(&self, id: PeerId) -> Result<Option<PeerRecord>, StoreError> {
        Ok(PeerRecord::from_bytes(&read(&self.path(format!("peer-{}", id.to_hex())))?).ok())
    }

    fn put_peer(&self, record: &PeerRecord) -> Result<(), StoreError> {
        fs::create_dir_all(&self.0).map_err(|e| StoreError(e.to_string()))?;
        private_write(&self.path(format!("peer-{}", record.id.to_hex())), &record.to_bytes())
    }

    fn remove_peer(&self, id: PeerId) -> Result<(), StoreError> {
        let _ = fs::remove_file(self.path(format!("peer-{}", id.to_hex())));
        Ok(())
    }
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// A request id as the simulator printed it: 32 hex digits.
fn request_id(hex: &str) -> HandoffId {
    assert!(hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()), "a request id is 32 hex digits");
    let mut raw = [0u8; 16];
    for (i, slot) in raw.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    HandoffId(raw)
}

/// Prints what the Mac says. An address never appears: a message that
/// carries one is named by its code only.
fn show(message: &Message) {
    match message {
        Message::Devices { problem: Some(reason), .. } => println!("the Mac could not read its devices: {reason}"),
        Message::Devices { problem: None, devices } => {
            println!("devices paired with the Mac:");
            for d in devices {
                println!("  {}  {}  {:<6} {}", d.id, if d.connected { "connected here   " } else { "not connected   " }, d.kind, d.name);
            }
        }
        Message::DeviceEvent { id, device, event, reason } => println!("event {event:?} {reason:?}  request {}  device {device}", id.to_hex()),
        _ => println!("(another message from the Mac, code {:#04x})", message.encode()[0]),
    }
}

#[test]
#[ignore = "by hand only: talks to a real peer-link node over TCP and, unless it runs with --dry-run, moves real Bluetooth devices"]
fn phone_simulator() {
    let dir: PathBuf = std::env::var_os("PHONE_SIM_DIR").expect("PHONE_SIM_DIR: a private directory for this phone's identity and pairing keys").into();
    let address: SocketAddr = std::env::var("PHONE_SIM_ADDRESS").expect("PHONE_SIM_ADDRESS: the Mac's peer-link node, ip:port").parse().expect("PHONE_SIM_ADDRESS must be ip:port");
    let store = FileStore(dir);
    let id = local_id_or_create(&store, &mut OsEntropy).unwrap();
    let local = LocalPeer::new(id, "Phone simulator");
    let mode = match variable("PHONE_SIM_CODE") {
        Some(code) => Mode::PairInitiator { code: OneTimeCode::parse(&code).unwrap() },
        None => {
            let wanted = variable("PHONE_SIM_PEER").map(|hex| PeerId::from_hex(&hex).expect("PHONE_SIM_PEER must be 32 hex digits"));
            let peers = store.peers().unwrap();
            let record = match (wanted, peers.as_slice()) {
                (Some(wanted), _) => peers.iter().find(|p| p.id == wanted).expect("that computer is not paired here; pair first with PHONE_SIM_CODE").clone(),
                (None, [one]) => one.clone(),
                (None, []) => panic!("nothing is paired yet: pair first with PHONE_SIM_CODE"),
                (None, many) => panic!("{} computers are paired; pick one with PHONE_SIM_PEER", many.len()),
            };
            Mode::SessionInitiator { expected: record }
        }
    };
    let mut link = Link::connect(&[address], local, mode, Box::new(OsEntropy) as BoxedEntropy).unwrap();
    let (_, paired) = link.establish(Duration::from_secs(10)).unwrap();
    let peer = link.peer().unwrap().clone();
    println!("{} \"{}\" ({}) at protocol version {}", if paired { "paired with" } else { "session with" }, peer.name, peer.id, link.version());
    if paired {
        store.put_peer(&peer).unwrap();
        let _ = link.send(&Message::Bye);
        println!("saved; now open a session without PHONE_SIM_CODE");
        return;
    }

    let release = variable("PHONE_SIM_RELEASE").map(|hex| DeviceId::from_str(&hex).expect("PHONE_SIM_RELEASE must be a device id from the list"));
    let connect = variable("PHONE_SIM_CONNECT").map(|hex| DeviceId::from_str(&hex).expect("PHONE_SIM_CONNECT must be a device id from the list"));
    let report = variable("PHONE_SIM_REPORT").map(|text| match text.as_str() {
        "got" => true,
        "gave-up" => false,
        _ => panic!("PHONE_SIM_REPORT must be got or gave-up"),
    });
    let after_ms: u64 = variable("PHONE_SIM_REPORT_AFTER_MS").and_then(|v| v.parse().ok()).unwrap_or(5_000);
    let seconds: u64 = variable("PHONE_SIM_SECONDS").and_then(|v| v.parse().ok()).unwrap_or(40);
    assert!(release.is_none() || connect.is_none(), "one request at a time");
    // Without a request the simulator lists the devices and listens: a
    // peer for the Mac app to show, and for a handoff started on the Mac
    // toward the phone to be refused.
    let device = release.or(connect);

    let mut raw = [0u8; 16];
    OsEntropy.fill(&mut raw);
    let mut id = HandoffId(raw);
    let mut reported = false;
    match variable("PHONE_SIM_REPORT_FOR") {
        // The report for a release an earlier run started, on a session
        // of its own: the Mac routes it to the hold-off.
        Some(hex) => {
            id = request_id(&hex);
            let device = device.expect("PHONE_SIM_RELEASE=<device id> names the device together with PHONE_SIM_REPORT_FOR");
            let got = report.expect("PHONE_SIM_REPORT=got or gave-up is needed with PHONE_SIM_REPORT_FOR");
            link.send(&Message::ReleaseReport { id, device, got }).unwrap();
            println!("reported on a new session: {}", if got { "the phone has the device" } else { "gave up" });
            reported = true;
        }
        None => {
            link.send(&Message::DeviceList).unwrap();
            if let Some(device) = device {
                link.send(&if release.is_some() { Message::ReleaseToMe { id, device } } else { Message::ConnectThere { id, device } }).unwrap();
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let Some(message) = link.recv(Duration::from_millis(200)).unwrap() else { continue };
        match message {
            Message::DeviceWhere { device } => {
                let _ = link.send(&Message::DeviceThere { device, paired: false, connected: false });
            }
            Message::Ping { token } => {
                let _ = link.send(&Message::Pong { token });
            }
            message => {
                show(&message);
                let over = matches!(message, Message::DeviceEvent { event: DeviceEvent::HoldOffEnded | DeviceEvent::BackOnMac | DeviceEvent::Nowhere | DeviceEvent::Connected | DeviceEvent::Failed, .. });
                // A release is answered once the Mac has let go.
                let released = matches!(message, Message::DeviceEvent { event: DeviceEvent::Released | DeviceEvent::KeptAway, .. });
                if release.is_some() && !reported && released {
                    if let (Some(got), Some(device)) = (report, device) {
                        std::thread::sleep(Duration::from_millis(after_ms));
                        link.send(&Message::ReleaseReport { id, device, got }).unwrap();
                        println!("reported: {}", if got { "the phone has the device" } else { "gave up" });
                        reported = true;
                    }
                } else if over && (connect.is_some() || reported || report.is_none()) {
                    break;
                }
            }
        }
    }
    let _ = link.send(&Message::Bye);
}
