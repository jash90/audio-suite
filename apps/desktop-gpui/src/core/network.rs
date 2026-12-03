//! The Network area: Tailscale, the stream's path, the "Manual address"
//! (typed, or picked from the tailnet peers) and the way back to the
//! receivers on the network. The view model, its palette entries, its
//! fallback rows and its feed lines, all from `UiState::internet`.

use crate::core::activity::{draft, ActivityFeed};
use crate::core::command::{entry, Area, Command, CommandKind, PaletteEntry};
use crate::core::fallback::{row, FallbackSection};
use crate::core::status::Status;
use crate::core::view_model::{OptionVm, Snapshot};

/// The palette group of this area.
pub const GROUP: &str = "Network";

/// One tailnet peer: a pick streams to its address.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerVm {
    pub name: String,
    /// The MagicDNS name (`None`: MagicDNS is off).
    pub dns_name: Option<String>,
    pub address: String,
    pub online: bool,
    /// The manual address is this peer.
    pub chosen: bool,
    /// "100.64.0.10 · offline".
    pub detail: String,
    pub command: Command,
}

impl PeerVm {
    /// The glyph of this peer's row: "online" for the chosen peer and for
    /// any peer that answers, "off" for one that does not.
    pub fn status(&self) -> Status {
        if self.chosen || self.online {
            Status::Ok
        } else {
            Status::Off
        }
    }
}

/// The Network area.
#[derive(Clone, Debug, PartialEq)]
pub struct NetworkVm {
    pub tailscale_status: Status,
    pub tailscale_label: String,
    /// "Wi-Fi (LAN)", "Tailscale, relayed", … while streaming.
    pub path_label: Option<String>,
    /// The saved manual address (`ip:port`).
    pub manual_address: Option<String>,
    /// "in use" (the stream goes there now) or "chosen" (it will).
    pub manual_tag: Option<&'static str>,
    /// The manual address is chosen: "Use receivers" applies.
    pub manual_chosen: bool,
    pub peers: Vec<PeerVm>,
    /// Shown instead of the peer list when it is empty. Neutral while the
    /// Tailscale state is not known yet.
    pub peers_empty: &'static str,
    /// The Internet quality rungs (the phone picks one too); empty when
    /// the core offers none.
    pub internet_qualities: Vec<OptionVm>,
    /// What the Internet profile does now ("WAN profile · Opus 96", …).
    pub profile_note: Option<String>,
}

/// The empty peer list's line per Tailscale state.
pub fn no_peers_text(tailscale: &str) -> &'static str {
    match tailscale {
        "on" => "No other devices with an address on your tailnet.",
        "notRunning" => "No Tailscale devices (Tailscale is not running).",
        "notInstalled" => "No Tailscale devices (Tailscale is not installed).",
        _ => "No Tailscale devices.",
    }
}

pub fn tailscale_status(tailscale: &str) -> Status {
    match tailscale {
        "on" => Status::Ok,
        "notRunning" | "notInstalled" => Status::Attention,
        _ => Status::Off,
    }
}

/// The address part of `ip:port` (IPv6 without brackets), to compare a
/// saved manual address with a peer's address.
fn host_of(address: &str) -> &str {
    match address.parse::<std::net::SocketAddr>() {
        Ok(_) => address
            .rsplit_once(':')
            .map_or(address, |(host, _)| host)
            .trim_start_matches('[')
            .trim_end_matches(']'),
        Err(_) => address,
    }
}

pub fn network_vm(snapshot: &Snapshot) -> NetworkVm {
    let i = &snapshot.ui.internet;
    let manual_host = i.manual_address.as_deref().map(host_of);
    let peers = i
        .peers
        .iter()
        .map(|p| {
            let dns_name = Some(p.dns_name.clone()).filter(|d| !d.is_empty());
            let state = if p.online { "online" } else { "offline" };
            PeerVm {
                chosen: i.use_manual_address && manual_host == Some(p.address.as_str()),
                detail: format!("{} · {state}", p.address),
                command: Command::UseManualAddress(p.address.clone()),
                name: p.name.clone(),
                dns_name,
                address: p.address.clone(),
                online: p.online,
            }
        })
        .collect();
    let manual_tag = if i.manual_in_use {
        Some("in use")
    } else if i.use_manual_address {
        Some("chosen")
    } else {
        None
    };
    let internet_qualities = i
        .internet_qualities
        .iter()
        .map(|q| OptionVm {
            label: q.label.clone(),
            note: None,
            selected: i.internet_quality == q.value,
            command: Command::SetInternetQuality(q.value.clone()),
        })
        .collect();
    NetworkVm {
        tailscale_status: tailscale_status(&i.tailscale),
        tailscale_label: i.tailscale_label.clone(),
        path_label: i.path_label.clone(),
        manual_address: i.manual_address.clone(),
        manual_tag,
        manual_chosen: i.use_manual_address,
        peers,
        peers_empty: no_peers_text(&i.tailscale),
        internet_qualities,
        profile_note: i.profile_note.clone(),
    }
}

/// A peer's palette and row label: its name and, when MagicDNS is on, the
/// full name.
pub fn peer_title(peer: &PeerVm) -> String {
    match &peer.dns_name {
        Some(dns) if dns != &peer.name => format!("{} ({dns})", peer.name),
        _ => peer.name.clone(),
    }
}

pub fn palette_entries(snapshot: &Snapshot, out: &mut Vec<PaletteEntry>) {
    let vm = network_vm(snapshot);
    out.push(
        entry(Command::EnterManualAddress, GROUP, "Stream to an address…").keywords(&[
            "manual",
            "ip",
            "tailscale",
            "magicdns",
            "host",
            "internet",
        ]),
    );
    for peer in &vm.peers {
        out.push(
            entry(
                peer.command.clone(),
                GROUP,
                format!("Stream to {} · {}", peer_title(peer), peer.detail),
            )
            .keywords(&["tailscale", "peer", "tailnet", "manual", "address"])
            .checked(peer.chosen),
        );
    }
    if vm.manual_chosen {
        out.push(
            entry(
                Command::UseReceivers,
                GROUP,
                "Use the receivers on the network",
            )
            .keywords(&["manual", "address", "bonjour", "automatic"]),
        );
    }
    for quality in &vm.internet_qualities {
        out.push(
            entry(
                quality.command.clone(),
                GROUP,
                format!("Internet quality: {}", quality.label),
            )
            .keywords(&["tailscale", "bitrate", "data", "wan"])
            .checked(quality.selected),
        );
    }
}

/// The area a failed Network command belongs to.
pub fn area_of(command: &Command) -> Option<Area> {
    matches!(
        command.kind(),
        CommandKind::UseManualAddress
            | CommandKind::UseReceivers
            | CommandKind::EnterManualAddress
            | CommandKind::SetInternetQuality
    )
    .then_some(Area::Network)
}

pub fn fallback_section(snapshot: &Snapshot) -> FallbackSection {
    let vm = network_vm(snapshot);
    let mut rows = vec![row(
        "tailscale",
        Area::Network,
        vm.tailscale_status,
        vm.tailscale_label.clone(),
        "",
    )];
    if let Some(path) = &vm.path_label {
        rows.push(row(
            "path",
            Area::Network,
            Status::Info,
            format!("Path: {path}"),
            "",
        ));
    }
    let manual = match (&vm.manual_address, vm.manual_tag) {
        (Some(address), Some(tag)) => format!("Manual address: {address} ({tag})"),
        (Some(address), None) => format!("Manual address: {address} (not used)"),
        (None, _) => "Manual address: none".to_owned(),
    };
    let mut manual_row = row(
        "manual",
        Area::Network,
        Status::Info,
        manual,
        "A phone's IP address or tailnet name, with an optional port. It wins over the receivers.",
    )
    .action("Type an address…", Command::EnterManualAddress);
    if vm.manual_chosen {
        manual_row = manual_row.action("Use receivers", Command::UseReceivers);
    }
    rows.push(manual_row);
    if vm.peers.is_empty() {
        rows.push(row(
            "peers-empty",
            Area::Network,
            Status::Off,
            vm.peers_empty,
            "",
        ));
    }
    for (i, peer) in vm.peers.iter().enumerate() {
        let status = peer.status();
        let r = row(
            format!("peer-{i}"),
            Area::Network,
            status,
            peer_title(peer),
            peer.detail.clone(),
        );
        rows.push(if peer.chosen {
            r
        } else {
            r.action("Stream here", peer.command.clone())
        });
    }
    if let Some(selected) = vm.internet_qualities.iter().find(|q| q.selected) {
        let (change, palette) = crate::core::fallback::change_in_palette();
        rows.push(
            row(
                "internet-quality",
                Area::Network,
                Status::Info,
                format!("Internet quality: {}", selected.label),
                vm.profile_note.clone().unwrap_or_default(),
            )
            .action(change, palette),
        );
    }
    FallbackSection {
        id: "network",
        title: "Network",
        rows,
    }
}

/// The manual address taking over the stream, and back.
pub fn observe(feed: &mut ActivityFeed, previous: Option<&Snapshot>, next: &Snapshot, at: f64) {
    let Some(previous) = previous else { return };
    let (now, before) = (&next.ui.internet, &previous.ui.internet);
    if now.manual_in_use && !before.manual_in_use {
        let address = now.manual_address.clone().unwrap_or_default();
        feed.push(
            draft(
                Status::Ok,
                Area::Network,
                format!("Streaming to {address}"),
                now.path_label.clone().unwrap_or_default(),
            )
            .key("manual")
            .primary("Show network", Command::Navigate(Area::Network)),
            at,
        );
    } else if !now.use_manual_address && before.use_manual_address {
        feed.push(
            draft(
                Status::Info,
                Area::Network,
                "Back to the receivers on the network",
                "",
            )
            .key("manual"),
            at,
        );
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;
    use suite_desktop_core::model::Choice;
    use suite_desktop_core::peers::PeerView;

    #[test]
    fn an_online_peer_is_ok_and_an_offline_one_is_off() {
        let vm = network_vm(&network_snapshot());
        let online = vm.peers.iter().find(|p| p.online).unwrap();
        let offline = vm.peers.iter().find(|p| !p.online).unwrap();
        assert_eq!((online.status(), offline.status()), (Status::Ok, Status::Off));
        let section = fallback_section(&network_snapshot());
        let glyphs: Vec<_> = section.rows.iter().filter(|r| r.id.starts_with("peer-")).map(|r| r.status).collect();
        assert!(!glyphs.contains(&Status::Info), "no peer row shows the info glyph: {glyphs:?}");
    }

    /// Tailscale on, two peers (fake tailnet: invented names, CGNAT test
    /// addresses), Internet qualities offered.
    pub fn network_snapshot() -> Snapshot {
        let mut s = rich_snapshot();
        let i = &mut s.ui.internet;
        i.tailscale = "on".into();
        i.tailscale_label = "Tailscale is on".into();
        i.peers = vec![
            PeerView {
                name: "peer-a".into(),
                dns_name: "peer-a.tailnet-example.ts.net".into(),
                address: "100.64.0.10".into(),
                online: true,
            },
            PeerView {
                name: "peer-b".into(),
                dns_name: String::new(),
                address: "100.64.0.20".into(),
                online: false,
            },
        ];
        i.internet_qualities = vec![
            Choice {
                value: "high".into(),
                label: "High".into(),
            },
            Choice {
                value: "standard".into(),
                label: "Standard".into(),
            },
        ];
        i.internet_quality = "standard".into();
        s
    }

    /// The manual address is chosen and in use (peer-a).
    pub fn manual_snapshot() -> Snapshot {
        let mut s = network_snapshot();
        s.ui.internet.manual_address = Some("100.64.0.10:58000".into());
        s.ui.internet.use_manual_address = true;
        s.ui.internet.manual_in_use = true;
        s
    }

    #[test]
    fn unknown_tailscale_reads_neutrally() {
        assert_eq!(no_peers_text("unknown"), "No Tailscale devices.");
        assert_eq!(no_peers_text(""), "No Tailscale devices.");
        assert_eq!(tailscale_status("unknown"), Status::Off);
        assert!(no_peers_text("notRunning").contains("not running"));
        assert!(no_peers_text("on").contains("tailnet"));
    }

    #[test]
    fn peers_show_their_address_state_and_magicdns_name() {
        let vm = network_vm(&network_snapshot());
        assert_eq!(vm.tailscale_status, Status::Ok);
        assert_eq!(
            peer_title(&vm.peers[0]),
            "peer-a (peer-a.tailnet-example.ts.net)"
        );
        assert_eq!(peer_title(&vm.peers[1]), "peer-b");
        assert_eq!(vm.peers[1].detail, "100.64.0.20 · offline");
        assert_eq!(
            vm.peers[0].command,
            Command::UseManualAddress("100.64.0.10".into())
        );
        assert!(!vm.peers[0].chosen);
        assert!(!vm.manual_chosen);
    }

    #[test]
    fn the_chosen_peer_is_marked_and_use_receivers_applies() {
        let vm = network_vm(&manual_snapshot());
        assert!(vm.peers[0].chosen);
        assert_eq!(vm.manual_tag, Some("in use"));
        let section = fallback_section(&manual_snapshot());
        let manual = section.rows.iter().find(|r| r.id == "manual").unwrap();
        assert_eq!(manual.actions[1].1, Command::UseReceivers);
        assert!(section
            .rows
            .iter()
            .find(|r| r.id == "peer-0")
            .unwrap()
            .actions
            .is_empty());
        let mut out = Vec::new();
        palette_entries(&manual_snapshot(), &mut out);
        assert!(out.iter().any(|e| e.command == Command::UseReceivers));
        assert!(out
            .iter()
            .any(|e| e.command == Command::UseManualAddress("100.64.0.10".into()) && e.checked));
    }

    #[test]
    fn ipv6_manual_addresses_match_their_peer() {
        assert_eq!(host_of("[fd7a:115c:a1e0::5]:58000"), "fd7a:115c:a1e0::5");
        assert_eq!(host_of("100.64.0.10:58000"), "100.64.0.10");
        assert_eq!(host_of("peer-a"), "peer-a");
    }

    #[test]
    fn the_empty_list_and_the_palette_without_peers() {
        let mut s = rich_snapshot();
        s.ui.internet.tailscale = "unknown".into();
        let section = fallback_section(&s);
        assert_eq!(
            section
                .rows
                .iter()
                .find(|r| r.id == "peers-empty")
                .unwrap()
                .title,
            "No Tailscale devices."
        );
        let mut out = Vec::new();
        palette_entries(&s, &mut out);
        assert_eq!(out.len(), 1, "only the typed address");
        assert_eq!(out[0].command, Command::EnterManualAddress);
    }

    #[test]
    fn internet_quality_is_offered_with_the_current_one_checked() {
        let mut out = Vec::new();
        palette_entries(&network_snapshot(), &mut out);
        let qualities: Vec<_> = out
            .iter()
            .filter(|e| e.label.starts_with("Internet quality"))
            .collect();
        assert_eq!(qualities.len(), 2);
        assert!(qualities
            .iter()
            .any(|e| e.checked && e.command == Command::SetInternetQuality("standard".into())));
    }

    #[test]
    fn feed_reports_the_manual_address_taking_over_and_back() {
        let mut feed = ActivityFeed::new();
        observe(
            &mut feed,
            Some(&network_snapshot()),
            &manual_snapshot(),
            1.0,
        );
        assert_eq!(feed.events()[0].title, "Streaming to 100.64.0.10:58000");
        observe(
            &mut feed,
            Some(&manual_snapshot()),
            &network_snapshot(),
            2.0,
        );
        assert_eq!(feed.events().len(), 1, "the line is replaced");
        assert_eq!(
            feed.events()[0].title,
            "Back to the receivers on the network"
        );
    }
}
