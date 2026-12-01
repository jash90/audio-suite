//! The `suite peer` flows over explicit dependencies (key store, devices,
//! entropy), so they run against fakes over loopback TCP in tests.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peer_link::connection::LocalPeer;
use peer_link::handoff::{HandoffManager, Outcome, Timeouts};
use peer_link::pairing::{OneTimeCode, PairingWindow};
use peer_link::{DeviceControl, DeviceInfo, DeviceKind, HandoffId, KeyStore, Message, Mode, PeerRecord, Reason};

use super::link::{BoxedEntropy, Link};
use super::runner::{describe, Finished, Runner};

pub type EntropyFactory = Arc<dyn Fn() -> BoxedEntropy + Send + Sync>;

#[derive(Clone)]
pub struct Ctx {
    pub store: Arc<dyn KeyStore>,
    pub devices: Arc<dyn DeviceControl>,
    pub local: LocalPeer,
    pub entropy: EntropyFactory,
    pub timeouts: Timeouts,
}

const HANDSHAKE: Duration = Duration::from_secs(10);

/// Shows-the-code side: accepts one pairing attempt on `listener`.
pub fn pair_show(ctx: &Ctx, listener: &TcpListener, code: OneTimeCode, window_ms: u64) -> Result<PeerRecord, String> {
    let window = PairingWindow::open(code, 0);
    let started = Instant::now();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() >= Duration::from_millis(window_ms) {
                    return Err("the code expired; nobody paired".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    let known = ctx.store.peers().map_err(|e| e.to_string())?;
    let mode = Mode::Responder { window: Some(window), known };
    let mut link = Link::start(stream, ctx.local.clone(), mode, (ctx.entropy)())?;
    let (peer, paired) = link.establish(HANDSHAKE)?;
    if !paired {
        return Err("the peer opened a session instead of pairing".into());
    }
    ctx.store.put_peer(&peer).map_err(|e| e.to_string())?;
    let _ = link.send(&Message::Bye);
    Ok(peer)
}

/// Typed-the-code side.
pub fn pair_join(ctx: &Ctx, addresses: &[SocketAddr], code: OneTimeCode) -> Result<PeerRecord, String> {
    let mut link = Link::connect(addresses, ctx.local.clone(), Mode::PairInitiator { code }, (ctx.entropy)())?;
    let (peer, _) = link.establish(HANDSHAKE)?;
    ctx.store.put_peer(&peer).map_err(|e| e.to_string())?;
    let _ = link.send(&Message::Bye);
    Ok(peer)
}

/// Serves one incoming session until the peer leaves and every handoff
/// has ended. `report` sees each finished handoff.
pub fn serve(ctx: &Ctx, stream: TcpStream, mut report: impl FnMut(&PeerRecord, &Finished)) -> Result<(), String> {
    let known = ctx.store.peers().map_err(|e| e.to_string())?;
    let mut link = Link::start(stream, ctx.local.clone(), Mode::Responder { window: None, known }, (ctx.entropy)())?;
    let (peer, _) = link.establish(HANDSHAKE)?;
    let manager = HandoffManager::new(ctx.local.id, peer.id, ctx.timeouts);
    let mut runner = Runner::new(link, manager, Arc::clone(&ctx.devices));
    loop {
        for f in runner.step(Duration::from_millis(100)) {
            report(&peer, &f);
        }
        if runner.link_lost() && runner.is_quiet() {
            return Ok(());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffPlan {
    /// Pull the device here (this computer takes over).
    Take,
    /// Push it to the peer (this computer releases).
    Give,
}

#[derive(Debug)]
pub struct HandoffReport {
    pub lines: Vec<String>,
    pub success: bool,
}

/// Opens a session with `peer` and moves `device`. With `dry_run` only
/// the states are read and the plan printed; no handoff message is sent.
pub fn handoff(ctx: &Ctx, addresses: &[SocketAddr], peer: &PeerRecord, device: &DeviceInfo, plan: HandoffPlan, dry_run: bool) -> Result<HandoffReport, String> {
    let here = ctx.devices.device(device.address).map_err(|e| format!("{}: {e}", device.address))?;
    let mut lines = Vec::new();
    if plan == HandoffPlan::Give && !here.connected && !dry_run {
        return Err(format!("{} is not connected here, so there is nothing to give", device.name));
    }
    let mut link = Link::connect(addresses, ctx.local.clone(), Mode::SessionInitiator { expected: peer.clone() }, (ctx.entropy)())?;
    let (peer, _) = link.establish(HANDSHAKE)?;
    if dry_run {
        link.send(&Message::DeviceQuery { address: device.address })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut there = None;
        while there.is_none() && Instant::now() < deadline {
            if let Some(Message::DeviceState { address, paired, connected }) = link.recv(Duration::from_millis(100))? {
                if address == device.address {
                    there = Some((paired, connected));
                }
            }
        }
        let _ = link.send(&Message::Bye);
        let (paired_there, connected_there) = there.ok_or("the peer did not answer the device query")?;
        let yes = |b: bool| if b { "yes" } else { "no" };
        lines.push(format!("device: {} ({}, {})", device.name, device.address, device.kind));
        lines.push(format!("here ({}): paired {}, connected {}", ctx.local.name, yes(here.paired), yes(here.connected)));
        lines.push(format!("{}: paired {}, connected {}", peer.name, yes(paired_there), yes(connected_there)));
        let (from, to) = match plan {
            HandoffPlan::Take => (peer.name.as_str(), ctx.local.name.as_str()),
            HandoffPlan::Give => (ctx.local.name.as_str(), peer.name.as_str()),
        };
        lines.push(format!("plan: {from} disconnects it, confirms, then {to} connects it; {from} reconnects it if {to} fails"));
        let holder_ok = match plan {
            HandoffPlan::Take => connected_there,
            HandoffPlan::Give => here.connected,
        };
        let target_paired = match plan {
            HandoffPlan::Take => here.paired,
            HandoffPlan::Give => paired_there,
        };
        if !holder_ok {
            lines.push(format!("warning: {from} does not have it connected now; the real handoff would be refused"));
        }
        if !target_paired {
            lines.push(format!("warning: it is not paired with {to}; pair it there first"));
        }
        lines.push("dry run: no device was disconnected or connected".into());
        return Ok(HandoffReport { lines, success: holder_ok && target_paired });
    }

    let manager = HandoffManager::new(ctx.local.id, peer.id, ctx.timeouts);
    let mut runner = Runner::new(link, manager, Arc::clone(&ctx.devices));
    let mut id = [0u8; 16];
    (ctx.entropy)().fill(&mut id);
    let id = HandoffId(id);
    let now = runner.now_ms();
    let started = match plan {
        HandoffPlan::Take => runner.manager.take(id, device.address, device.kind, now),
        HandoffPlan::Give => runner.manager.give(id, device.address, device.kind, now),
    };
    let actions = started.map_err(|reason| reason.to_string())?;
    let mut ignored = Vec::new();
    runner.apply(actions, &mut ignored);
    let t = ctx.timeouts;
    let limit = Duration::from_millis(t.ready_ms + t.await_released_ms + t.acquire_ms + t.await_taken_ms + t.reclaim_ms);
    let finished = runner.run_until_finished(id, limit).ok_or("the handoff did not finish in time")?;
    let _ = runner.link.send(&Message::Bye);
    // Already connected here (multipoint headphones) and the peer has no
    // link to release: the device is where the user wants it.
    let already_here = plan == HandoffPlan::Take && here.connected && finished.outcome == Outcome::Refused(Reason::NotHolder);
    if already_here {
        lines.push(format!("{} is already connected here and not on {}", device.name, peer.name));
    } else {
        lines.push(describe(finished.outcome, finished.role));
    }
    let success = finished.outcome == Outcome::Moved || already_here;
    if !success && device.kind == DeviceKind::Hid && plan == HandoffPlan::Take {
        lines.extend(hid_fallback(&device.name));
    }
    Ok(HandoffReport { lines, success })
}

/// What to do when an Apple HID peripheral does not reconnect
/// (`docs/m8-spec.md`, section 2.3).
pub fn hid_fallback(name: &str) -> Vec<String> {
    vec![
        format!("{name} may keep a pairing for one computer only; public macOS API cannot copy it over."),
        "To pair it here: switch it off and on, then pair it in System Settings > Bluetooth,".into(),
        "or connect it to this Mac with its cable and switch it on. Then run the handoff again.".into(),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peer_link::device::FakeDevices;
    use peer_link::entropy::TestEntropy;
    use peer_link::handoff::Role;
    use peer_link::{DeviceAddress, MemoryKeyStore, PeerId};

    use super::*;

    const KB: DeviceAddress = DeviceAddress([0x04, 0x52, 0xc7, 0, 0, 1]);

    fn kb(connected: bool) -> DeviceInfo {
        DeviceInfo { address: KB, name: "Magic Keyboard".into(), kind: DeviceKind::Hid, paired: true, connected }
    }

    fn ctx(id: u8, name: &str, connected: bool, seed: u64) -> (Ctx, Arc<FakeDevices>) {
        let counter = Arc::new(AtomicU64::new(seed * 1000));
        let entropy: EntropyFactory = Arc::new(move || Box::new(TestEntropy::new(counter.fetch_add(1, Ordering::SeqCst))) as BoxedEntropy);
        let devices = Arc::new(FakeDevices::new([kb(connected)]));
        // Generous: no test waits for a deadline, and the build host may be loaded.
        let timeouts = Timeouts { ready_ms: 20_000, release_ms: 15_000, await_released_ms: 30_000, acquire_ms: 15_000, await_taken_ms: 30_000, reclaim_ms: 15_000 };
        let c = Ctx { store: Arc::new(MemoryKeyStore::new()), devices: devices.clone(), local: LocalPeer::new(PeerId([id; 16]), name), entropy, timeouts };
        (c, devices)
    }

    fn pair(a: &Ctx, b: &Ctx) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shower = b.clone();
        let t = std::thread::spawn(move || pair_show(&shower, &listener, OneTimeCode::parse("135790").unwrap(), 10_000));
        let on_a = pair_join(a, &[addr], OneTimeCode::parse("135790").unwrap()).unwrap();
        let on_b = t.join().unwrap().unwrap();
        assert_eq!(on_a.key, on_b.key);
        addr
    }

    /// Starts a listener for `b` that serves sessions; returns its address.
    fn listen(b: &Ctx) -> (SocketAddr, std::sync::mpsc::Receiver<Finished>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let b = b.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                let _ = serve(&b, stream, |_, f| {
                    let _ = tx.send(f.clone());
                });
            }
        });
        (addr, rx)
    }

    #[test]
    fn pair_then_pull_a_keyboard_over_loopback() {
        let (a, a_dev) = ctx(0x10, "Laptop", false, 1);
        let (b, b_dev) = ctx(0xf0, "Desk", true, 2);
        pair(&a, &b);
        assert_eq!(a.store.peers().unwrap()[0].name, "Desk");
        assert_eq!(b.store.peers().unwrap()[0].name, "Laptop");

        let (addr, served) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(false), HandoffPlan::Take, false).unwrap();
        assert!(report.success, "{:?}", report.lines);
        assert!(a_dev.is_connected(KB) && !b_dev.is_connected(KB));
        let f = served.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((f.role, f.outcome), (Role::Releaser, Outcome::Moved));
    }

    #[test]
    fn dry_run_reads_both_sides_and_changes_nothing() {
        let (a, a_dev) = ctx(0x10, "Laptop", false, 3);
        let (b, b_dev) = ctx(0xf0, "Desk", true, 4);
        pair(&a, &b);
        let (addr, _) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(false), HandoffPlan::Take, true).unwrap();
        assert!(report.success, "{:?}", report.lines);
        assert!(report.lines.iter().any(|l| l.contains("Desk: paired yes, connected yes")));
        assert!(a_dev.calls().is_empty() && b_dev.calls().is_empty());
    }

    #[test]
    fn failed_take_over_rolls_back_and_prints_the_hid_fallback() {
        let (a, a_dev) = ctx(0x10, "Laptop", false, 5);
        let (b, b_dev) = ctx(0xf0, "Desk", true, 6);
        a_dev.fail_connect(KB, peer_link::DeviceError::Os(-1));
        pair(&a, &b);
        let (addr, served) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(false), HandoffPlan::Take, false).unwrap();
        assert!(!report.success);
        assert!(report.lines.iter().any(|l| l.contains("cable")));
        assert!(b_dev.is_connected(KB));
        assert_eq!(served.recv_timeout(Duration::from_secs(5)).unwrap().outcome, Outcome::RolledBack);
    }

    #[test]
    fn multipoint_pull_still_releases_on_the_peer() {
        // Connected on both: the peer must let go so the audio moves here.
        let (a, a_dev) = ctx(0x10, "Laptop", true, 13);
        let (b, b_dev) = ctx(0xf0, "Desk", true, 14);
        pair(&a, &b);
        let (addr, _) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(true), HandoffPlan::Take, false).unwrap();
        assert!(report.success, "{:?}", report.lines);
        assert!(a_dev.is_connected(KB) && !b_dev.is_connected(KB));
    }

    #[test]
    fn pull_of_a_device_only_here_reports_already_here() {
        let (a, _) = ctx(0x10, "Laptop", true, 15);
        let (b, b_dev) = ctx(0xf0, "Desk", false, 16);
        pair(&a, &b);
        let (addr, _) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(true), HandoffPlan::Take, false).unwrap();
        assert!(report.success);
        assert!(report.lines[0].contains("already connected here"), "{:?}", report.lines);
        assert!(!b_dev.is_connected(KB));
    }

    #[test]
    fn give_pushes_to_the_peer() {
        let (a, a_dev) = ctx(0x10, "Laptop", true, 7);
        let (b, b_dev) = ctx(0xf0, "Desk", false, 8);
        pair(&a, &b);
        let (addr, _) = listen(&b);
        let peer = a.store.peers().unwrap().remove(0);
        let report = handoff(&a, &[addr], &peer, &kb(true), HandoffPlan::Give, false).unwrap();
        assert!(report.success, "{:?}", report.lines);
        assert!(!a_dev.is_connected(KB) && b_dev.is_connected(KB));
    }

    #[test]
    fn wrong_code_pairs_nothing() {
        let (a, _) = ctx(0x10, "Laptop", false, 9);
        let (b, _) = ctx(0xf0, "Desk", true, 10);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shower = b.clone();
        let t = std::thread::spawn(move || pair_show(&shower, &listener, OneTimeCode::parse("111111").unwrap(), 10_000));
        assert!(pair_join(&a, &[addr], OneTimeCode::parse("222222").unwrap()).is_err());
        assert!(t.join().unwrap().is_err());
        assert!(a.store.peers().unwrap().is_empty() && b.store.peers().unwrap().is_empty());
    }

    #[test]
    fn an_unpaired_computer_cannot_open_a_session() {
        let (a, _) = ctx(0x10, "Laptop", false, 11);
        let (b, b_dev) = ctx(0xf0, "Desk", true, 12);
        let (addr, _) = listen(&b);
        let fake_peer = PeerRecord { id: b.local.id, name: "Desk".into(), key: peer_link::PairingKey([1; 32]) };
        assert!(handoff(&a, &[addr], &fake_peer, &kb(false), HandoffPlan::Take, false).is_err());
        assert!(b_dev.calls().is_empty());
    }
}
