//! `suite peer`: pairing, listing and handing devices over between the
//! user's computers (M8, `docs/m8-spec.md`). macOS only for now.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]


pub const USAGE: &str = "  suite peer pair [--code NNNNNN] [--peer NAME] [--connect HOST:PORT] [--seconds S]
      Without --code: show a one-time code and wait for another computer.
      With --code: pair with the computer showing that code.
  suite peer list [--devices] [--seconds S]
      Paired computers (and which are online), or this computer's paired
      Bluetooth devices.
  suite peer listen [--dry-run] [--port P]
      Serve handoff requests from paired computers (keep it running).
      --dry-run logs releases and connects instead of doing them.
  suite peer handoff <device> [--peer NAME] [--give] [--dry-run] [--connect HOST:PORT]
      Bring a Bluetooth device (address or name) here from a paired computer
      running `suite peer listen`; --give sends it there instead. --dry-run
      checks both sides and changes nothing.";

#[derive(Debug, Clone, PartialEq)]
pub enum PeerCommand {
    Pair { code: Option<String>, peer: Option<String>, connect: Option<String>, seconds: f64 },
    List { devices: bool, seconds: f64 },
    Listen { dry_run: bool, port: u16 },
    Handoff { device: String, peer: Option<String>, give: bool, dry_run: bool, connect: Option<String> },
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<PeerCommand, String> {
    let sub = args.next().ok_or("suite peer needs a command: pair, list, listen or handoff")?;
    let mut code = None;
    let mut peer = None;
    let mut connect = None;
    let mut seconds = None;
    let mut devices = false;
    let mut dry_run = false;
    let mut give = false;
    let mut port = 0u16;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| inline.clone().or_else(|| args.next()).ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--code" => code = Some(value("--code")?),
            "--peer" => peer = Some(value("--peer")?),
            "--connect" => connect = Some(value("--connect")?),
            "--seconds" => {
                let text = value("--seconds")?;
                seconds = Some(text.parse::<f64>().ok().filter(|s| *s > 0.0).ok_or(format!("bad --seconds \"{text}\""))?);
            }
            "--port" => {
                let text = value("--port")?;
                port = text.parse().map_err(|_| format!("bad --port \"{text}\""))?;
            }
            "--devices" => devices = true,
            "--dry-run" => dry_run = true,
            "--give" => give = true,
            other if other.starts_with("--") => return Err(format!("unknown option \"{other}\"")),
            _ => positional.push(arg),
        }
    }
    let allow = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("unknown option \"{what}\" for suite peer {sub}")) };
    let command = match sub.as_str() {
        "pair" => {
            allow(!devices && !dry_run && !give && port == 0 && positional.is_empty(), "--devices/--dry-run/--give/--port/argument")?;
            PeerCommand::Pair { code, peer, connect, seconds: seconds.unwrap_or(5.0) }
        }
        "list" => {
            allow(code.is_none() && peer.is_none() && connect.is_none() && !dry_run && !give && port == 0 && positional.is_empty(), "flag")?;
            PeerCommand::List { devices, seconds: seconds.unwrap_or(2.0) }
        }
        "listen" => {
            allow(code.is_none() && peer.is_none() && connect.is_none() && !devices && !give && seconds.is_none() && positional.is_empty(), "flag")?;
            PeerCommand::Listen { dry_run, port }
        }
        "handoff" => {
            allow(code.is_none() && !devices && port == 0 && seconds.is_none(), "flag")?;
            let device = match positional.as_slice() {
                [one] => one.clone(),
                [] => return Err("suite peer handoff needs a device (address or name)".into()),
                _ => return Err("suite peer handoff takes one device".into()),
            };
            PeerCommand::Handoff { device, peer, give, dry_run, connect }
        }
        other => return Err(format!("unknown peer command \"{other}\"")),
    };
    Ok(command)
}

#[cfg(not(target_os = "macos"))]
pub fn run(_command: PeerCommand) -> Result<(), String> {
    Err("suite peer is macOS-only for now (Windows and Linux are paused)".into())
}

#[cfg(target_os = "macos")]
pub use macos::run;

#[cfg(target_os = "macos")]
mod macos {
    use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use discovery::{BrowseEvent, Discovery, MdnsDiscovery};
    use peer_link::connection::LocalPeer;
    use peer_link::device::{find_device, DryRunDevices};
    use peer_link::discovery::{advertisement, parse_announcement, PeerAnnouncement, PEER_SERVICE_TYPE};
    use peer_link::handoff::Timeouts;
    use peer_link::macos::{IoBluetoothControl, KeychainStore};
    use peer_link::pairing::{OneTimeCode, CODE_LIFETIME_MS};
    use peer_link::store::local_id_or_create;
    use peer_link::{DeviceControl, KeyStore, OsEntropy, PeerRecord};

    use peer_link::net::flows::{self as core, Ctx};
    use peer_link::net::runner::describe;
    use peer_link::net::{BoxedEntropy, EntropyFactory, Plan};

    use super::PeerCommand;

    fn context(dry_run: bool) -> Result<Ctx, String> {
        let store: Arc<dyn KeyStore> = Arc::new(KeychainStore::system());
        let id = local_id_or_create(store.as_ref(), &mut OsEntropy).map_err(|e| e.to_string())?;
        let devices: Arc<dyn DeviceControl> =
            if dry_run { Arc::new(DryRunDevices::new(IoBluetoothControl::system())) } else { Arc::new(IoBluetoothControl::system()) };
        let entropy: EntropyFactory = Arc::new(|| Box::new(OsEntropy) as BoxedEntropy);
        Ok(Ctx { store, devices, local: LocalPeer::new(id, crate::identity::device_name()), entropy, timeouts: Timeouts::default() })
    }

    fn browse(seconds: f64) -> Result<Vec<PeerAnnouncement>, String> {
        let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
        let events = discovery.browse(PEER_SERVICE_TYPE).map_err(|e| e.to_string())?;
        let mut found: Vec<PeerAnnouncement> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < deadline {
            match events.recv_timeout(Duration::from_millis(50)) {
                Ok(BrowseEvent::Resolved(instance)) => {
                    if let Some(a) = parse_announcement(&instance) {
                        found.retain(|f| f.instance_name != a.instance_name);
                        found.push(a);
                    }
                }
                Ok(BrowseEvent::Removed { instance_name, .. }) => found.retain(|f| f.instance_name != instance_name),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(found)
    }

    fn socket_addrs(a: &PeerAnnouncement) -> Vec<SocketAddr> {
        a.addresses.iter().map(|ip| SocketAddr::new(*ip, a.port)).collect()
    }

    fn resolve(connect: &str) -> Result<Vec<SocketAddr>, String> {
        connect.to_socket_addrs().map(|a| a.collect()).map_err(|e| format!("{connect}: {e}"))
    }

    fn bind(port: u16) -> Result<TcpListener, String> {
        TcpListener::bind(("::", port)).or_else(|_| TcpListener::bind(("0.0.0.0", port))).map_err(|e| format!("listen: {e}"))
    }

    fn pick_peer(store: &dyn KeyStore, wanted: Option<&str>) -> Result<PeerRecord, String> {
        let peers = store.peers().map_err(|e| e.to_string())?;
        let matches: Vec<PeerRecord> = match wanted {
            None => peers,
            Some(w) => {
                let w = w.to_lowercase();
                peers.into_iter().filter(|p| p.id.to_hex() == w || p.name.to_lowercase().contains(&w)).collect()
            }
        };
        match matches.len() {
            1 => Ok(matches.into_iter().next().expect("one")),
            0 => Err("no matching paired computer; pair first with `suite peer pair`".into()),
            n => Err(format!("{n} paired computers match; choose one with --peer")),
        }
    }

    pub fn run(command: PeerCommand) -> Result<(), String> {
        match command {
            PeerCommand::Pair { code: None, .. } => {
                let ctx = context(false)?;
                let listener = bind(0)?;
                let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
                let _ad = discovery.advertise(advertisement(&ctx.local.name, ctx.local.id, port, true)).map_err(|e| e.to_string())?;
                let code = OneTimeCode::generate(&mut OsEntropy);
                println!("listening on port {port}");
                println!("pairing code: {}  (valid {} s, one attempt)", code.display(), CODE_LIFETIME_MS / 1000);
                println!("on the other computer run: suite peer pair --code {}", code.as_str());
                let peer = core::pair_show(&ctx, &listener, code, CODE_LIFETIME_MS)?;
                println!("paired with \"{}\" ({})", peer.name, peer.id);
                Ok(())
            }
            PeerCommand::Pair { code: Some(code), peer, connect, seconds } => {
                let ctx = context(false)?;
                let code = OneTimeCode::parse(&code).map_err(|e| e.to_string())?;
                let addresses = match connect {
                    Some(c) => resolve(&c)?,
                    None => {
                        let open: Vec<PeerAnnouncement> = browse(seconds)?
                            .into_iter()
                            .filter(|a| a.pairing && a.id != ctx.local.id)
                            .filter(|a| peer.as_deref().is_none_or(|p| a.instance_name.to_lowercase().contains(&p.to_lowercase())))
                            .collect();
                        match open.as_slice() {
                            [one] => socket_addrs(one),
                            [] => return Err("no computer is showing a pairing code (or use --connect)".into()),
                            many => return Err(format!("{} computers are showing a code; choose one with --peer", many.len())),
                        }
                    }
                };
                let paired = core::pair_join(&ctx, &addresses, code)?;
                println!("paired with \"{}\" ({})", paired.name, paired.id);
                Ok(())
            }
            PeerCommand::List { devices: true, .. } => {
                let control = IoBluetoothControl::system();
                let list = control.paired_devices().map_err(|e| e.to_string())?;
                if list.is_empty() {
                    println!("no paired Bluetooth devices");
                }
                for d in list {
                    println!("{} {}  {:<6} {}", if d.connected { "*" } else { " " }, d.address, d.kind.to_string(), d.name);
                }
                Ok(())
            }
            PeerCommand::List { devices: false, seconds } => {
                let store = KeychainStore::system();
                let id = local_id_or_create(&store, &mut OsEntropy).map_err(|e| e.to_string())?;
                println!("this computer: \"{}\" ({id})", crate::identity::device_name());
                let peers = store.peers().map_err(|e| e.to_string())?;
                if peers.is_empty() {
                    println!("no paired computers; pair with `suite peer pair`");
                    return Ok(());
                }
                let online = browse(seconds)?;
                for p in peers {
                    let state = if online.iter().any(|a| a.id == p.id) { "online" } else { "offline" };
                    println!("  {:<7} \"{}\" ({})", state, p.name, p.id);
                }
                Ok(())
            }
            PeerCommand::Listen { dry_run, port } => {
                let ctx = context(dry_run)?;
                let listener = bind(port)?;
                let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
                let _ad = discovery.advertise(advertisement(&ctx.local.name, ctx.local.id, port, false)).map_err(|e| e.to_string())?;
                println!("listening on port {port} as \"{}\"{}", ctx.local.name, if dry_run { " (dry run)" } else { "" });
                // One shared table of claims and hold-offs for every session
                // this listener serves.
                let shared = core::Shared::new();
                for stream in listener.incoming() {
                    let stream = match stream {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("accept: {e}");
                            continue;
                        }
                    };
                    let ctx = ctx.clone();
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        let result = core::serve(shared, &ctx, stream, |peer, f| {
                            println!("{} {}: {}", peer.name, f.address, describe(f.outcome, f.role));
                        });
                        if let Err(e) = result {
                            eprintln!("session: {e}");
                        }
                    });
                }
                Ok(())
            }
            PeerCommand::Handoff { device, peer, give, dry_run, connect } => {
                let ctx = context(dry_run)?;
                let peer = pick_peer(ctx.store.as_ref(), peer.as_deref())?;
                let devices = ctx.devices.paired_devices().map_err(|e| e.to_string())?;
                let device = find_device(&devices, &device)?;
                let addresses = match connect {
                    Some(c) => resolve(&c)?,
                    None => {
                        let found = browse(5.0)?;
                        let a = found
                            .iter()
                            .find(|a| a.id == peer.id && !a.pairing)
                            .ok_or(format!("\"{}\" is not online; run `suite peer listen` there", peer.name))?;
                        socket_addrs(a)
                    }
                };
                let plan = if give { Plan::Give } else { Plan::Take };
                let report = core::handoff(&ctx, &addresses, &peer, &device, plan, dry_run)?;
                for line in &report.lines {
                    println!("{line}");
                }
                if report.success {
                    Ok(())
                } else {
                    Err("handoff did not complete".into())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<PeerCommand, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(p(&["pair"]).unwrap(), PeerCommand::Pair { code: None, peer: None, connect: None, seconds: 5.0 });
        assert_eq!(
            p(&["pair", "--code", "123 456", "--peer=Desk", "--connect", "desk.local:5000"]).unwrap(),
            PeerCommand::Pair { code: Some("123 456".into()), peer: Some("Desk".into()), connect: Some("desk.local:5000".into()), seconds: 5.0 }
        );
        assert_eq!(p(&["list", "--devices"]).unwrap(), PeerCommand::List { devices: true, seconds: 2.0 });
        assert_eq!(p(&["listen", "--dry-run", "--port", "50500"]).unwrap(), PeerCommand::Listen { dry_run: true, port: 50500 });
        assert_eq!(
            p(&["handoff", "Magic Keyboard", "--give", "--dry-run", "--peer", "Studio"]).unwrap(),
            PeerCommand::Handoff { device: "Magic Keyboard".into(), peer: Some("Studio".into()), give: true, dry_run: true, connect: None }
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(p(&[]).is_err());
        assert!(p(&["bogus"]).is_err());
        assert!(p(&["handoff"]).is_err());
        assert!(p(&["handoff", "a", "b"]).is_err());
        assert!(p(&["handoff", "a", "--code", "1"]).is_err());
        assert!(p(&["pair", "--dry-run"]).is_err());
        assert!(p(&["list", "--give"]).is_err());
        assert!(p(&["listen", "--port", "x"]).is_err());
        assert!(p(&["listen", "--bogus"]).is_err());
        assert!(p(&["pair", "--seconds", "0"]).is_err());
        assert!(p(&["pair", "--code"]).is_err());
    }
}
