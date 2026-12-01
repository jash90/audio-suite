//! Port of the address, failover, Tailscale and selection cases of
//! `InternetModeTests.swift` (the protocol, keepalive, profile and WAN cases
//! live elsewhere).

use bridge_proto::failover::{Path, PathFailover};
use bridge_proto::quality::{StreamPath, TailscalePath};
use bridge_proto::selection::{ReceiverSelection, ReceiverSelectionStatus, ReceiverTarget};
use bridge_proto::tailscale::TailscaleStatus;
use bridge_proto::trust::{NetworkAddress, NetworkAddressKind};

// MARK: - Address classification + trust

#[test]
fn tailscale_ranges_lan_loopback_and_public_are_told_apart() {
    use NetworkAddressKind::*;
    assert_eq!(NetworkAddress::kind("100.64.0.1"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("100.90.20.2"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("100.127.255.254"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("100.63.255.255"), Some(Other)); // just below 100.64/10
    assert_eq!(NetworkAddress::kind("100.128.0.1"), Some(Other)); // just above
    assert_eq!(NetworkAddress::kind("fd7a:115c:a1e0::5a:2"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("[fd7a:115c:a1e0:ab12::1]"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("fd7a:115c:a1e1::1"), Some(Lan)); // other ULA: local
    assert_eq!(NetworkAddress::kind("192.168.10.131"), Some(Lan));
    assert_eq!(NetworkAddress::kind("10.1.2.3"), Some(Lan));
    assert_eq!(NetworkAddress::kind("172.16.0.9"), Some(Lan));
    assert_eq!(NetworkAddress::kind("169.254.3.4"), Some(Lan));
    assert_eq!(NetworkAddress::kind("fe80::1%en0"), Some(Lan));
    assert_eq!(NetworkAddress::kind("127.0.0.1"), Some(Loopback));
    assert_eq!(NetworkAddress::kind("::1"), Some(Loopback));
    assert_eq!(NetworkAddress::kind("::ffff:100.100.1.1"), Some(Tailnet));
    assert_eq!(NetworkAddress::kind("::ffff:192.168.1.1"), Some(Lan));
    assert_eq!(NetworkAddress::kind("8.8.8.8"), Some(Other));
    assert_eq!(NetworkAddress::kind("2a00:1450:4001::200e"), Some(Other));
    assert_eq!(NetworkAddress::kind("test-phone-1"), None); // MagicDNS host name
    assert_eq!(NetworkAddress::kind("test-phone-1.tailabc123.ts.net"), None);
    assert!(!NetworkAddress::is_ip_literal("test-mac-1"));
    assert!(NetworkAddress::is_ip_literal("100.90.10.1"));
}

#[test]
fn control_commands_are_trusted_from_lan_loopback_and_tailnet_only() {
    assert!(NetworkAddress::is_trusted_for_control(NetworkAddress::kind("192.168.1.20")));
    assert!(NetworkAddress::is_trusted_for_control(NetworkAddress::kind("100.90.10.1")));
    assert!(NetworkAddress::is_trusted_for_control(NetworkAddress::kind("fd7a:115c:a1e0::5a:1")));
    assert!(NetworkAddress::is_trusted_for_control(NetworkAddress::kind("127.0.0.1")));
    assert!(!NetworkAddress::is_trusted_for_control(NetworkAddress::kind("8.8.8.8")));
    assert!(!NetworkAddress::is_trusted_for_control(NetworkAddress::kind("100.128.0.1")));
    assert!(!NetworkAddress::is_trusted_for_control(None));
}

#[test]
fn addresses_are_ordered_ipv4_first_and_deduplicated() {
    assert_eq!(
        NetworkAddress::ordered(&["fd7a:115c:a1e0::2", "100.64.0.2", "100.64.0.2", "100.64.0.1"]),
        vec!["100.64.0.1", "100.64.0.2", "fd7a:115c:a1e0::2"]
    );
}

// MARK: - Failover

const PHONE_V4: &str = "100.90.20.2";
const PHONE_V6: &str = "fd7a:115c:a1e0::5a:2";

fn remote(address: &str) -> Option<Path> {
    Some(Path::Remote(address.to_owned()))
}

#[test]
fn lan_to_tailnet_and_back_when_the_receiver_is_announced_again() {
    let mut failover = PathFailover::new(true, &[PHONE_V4, PHONE_V6], 0.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    failover.path_alive(1.0);
    // The phone left the Wi-Fi; its Bonjour record is still cached.
    failover.path_failed(10.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.path_alive(11.0);
    // Bonjour finally drops the record: nothing changes.
    failover.set_local_available(false, 30.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    // Back on the Wi-Fi: the receiver re-registers.
    failover.set_local_available(true, 90.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    assert!(!failover.is_local_failed());
}

#[test]
fn lan_evidence_switches_back_only_after_the_doubling_backoff() {
    let mut failover = PathFailover::new(true, &[PHONE_V4], 0.0);
    failover.path_failed(10.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.local_evidence(15.0); // 5 s < 10 s backoff
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.local_evidence(21.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    // The LAN path fails again: back to the tailnet, now 20 s backoff.
    failover.path_failed(24.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.local_evidence(40.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.local_evidence(44.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    // Keepalives on the LAN reset the backoff.
    failover.path_alive(45.0);
    failover.path_failed(100.0);
    failover.local_evidence(110.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
}

#[test]
fn losing_the_bonjour_endpoint_alone_keeps_a_working_local_path() {
    let mut failover = PathFailover::new(true, &[PHONE_V4], 0.0);
    failover.set_local_available(false, 1.0); // receiver app restart
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    failover.set_local_available(true, 2.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
}

#[test]
fn remote_addresses_rotate_on_failure_and_are_retried_after_the_cooldown() {
    let mut failover = PathFailover::new(false, &[PHONE_V4, PHONE_V6], 0.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.path_failed(5.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V6));
    failover.path_failed(10.0);
    // Both failed: the one that failed longest ago is retried.
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    failover.path_failed(12.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V6));
    // 15 s after its failure, v4 is usable again and preferred.
    failover.path_failed(26.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
}

#[test]
fn stored_addresses_arriving_later_rescue_a_target_bonjour_lost() {
    let mut failover = PathFailover::new(false, &[], 0.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local)); // nothing else: keep resolving
    failover.set_remote_addresses(&[PHONE_V4], 1.0);
    assert_eq!(failover.current().cloned(), remote(PHONE_V4));
    // A manual entry replaces the address list; the current one is gone.
    failover.set_remote_addresses(&["test-phone-1"], 2.0);
    assert_eq!(failover.current().cloned(), remote("test-phone-1"));
    failover.set_remote_addresses(&["test-phone-1", "test-phone-1", " "], 3.0);
    assert_eq!(failover.remote_addresses(), ["test-phone-1"]);
}

#[test]
fn only_the_local_path_is_retried_forever() {
    let mut failover = PathFailover::new(true, &[], 0.0);
    failover.path_failed(3.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
    failover.path_failed(6.0);
    assert_eq!(failover.current().cloned(), Some(Path::Local));
}

// MARK: - Tailscale peers

const FIXTURE: &str = r#"
    {
      "Version": "1.90.6", "BackendState": "Running", "TailscaleIPs": ["100.90.10.1"],
      "Self": {"ID": "n1", "HostName": "Test Mac (1)", "DNSName": "test-mac-1.tailabc123.ts.net.",
               "OS": "macOS", "TailscaleIPs": ["fd7a:115c:a1e0::5a:1", "100.90.10.1"],
               "Online": true, "CurAddr": "", "Relay": "dr1"},
      "MagicDNSSuffix": "tailabc123.ts.net",
      "Peer": {
        "nodekey:a": {"ID": "p1", "HostName": "localhost", "DNSName": "test-phone-1.tailabc123.ts.net.", "OS": "iOS",
                      "TailscaleIPs": ["100.90.20.2", "fd7a:115c:a1e0::5a:2"], "Online": true,
                      "Active": true, "CurAddr": "203.0.113.4:41641", "Relay": "dr1", "LastSeen": "0001-01-01T00:00:00Z"},
        "nodekey:b": {"ID": "p2", "HostName": "localhost", "DNSName": "test-pad-1.tailabc123.ts.net.", "OS": "iOS",
                      "TailscaleIPs": ["100.70.1.2"], "Online": true, "Active": true, "CurAddr": "", "Relay": "dr2"},
        "nodekey:c": {"ID": "p3", "HostName": "localhost", "DNSName": "test-spare-1.tailabc123.ts.net.", "OS": "iOS",
                      "TailscaleIPs": ["100.80.9.9"], "Online": false, "Active": false, "CurAddr": "", "Relay": "dr1",
                      "LastSeen": "2026-10-25T21:48:19.1Z"},
        "nodekey:d": {"ID": "p4", "HostName": "vps102", "DNSName": "vps102.tailabc123.ts.net.", "OS": "linux",
                      "TailscaleIPs": ["100.90.30.3"], "Online": true, "Active": false, "CurAddr": "", "Relay": "dr3"}
      },
      "User": {}
    }
    "#;

#[test]
fn peer_list_parse_ios_peers_online_state_direct_vs_relay_own_addresses() {
    let status = TailscaleStatus::parse(FIXTURE.as_bytes()).expect("status document");
    assert!(status.is_running());
    assert_eq!(status.self_name, "test-mac-1");
    assert_eq!(status.self_addresses, vec!["100.90.10.1", "fd7a:115c:a1e0::5a:1"]);
    assert_eq!(status.peers.len(), 4);
    let ios = status.ios_peers();
    assert_eq!(ios.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["test-pad-1", "test-phone-1", "test-spare-1"]);
    let phone = status.peer_owning("100.90.20.2").expect("owner");
    assert_eq!(phone.name, "test-phone-1");
    assert_eq!(phone.dns_name, "test-phone-1.tailabc123.ts.net");
    assert!(phone.online);
    assert_eq!(phone.path(), TailscalePath::Direct);
    assert_eq!(phone.preferred_address(), Some("100.90.20.2"));
    assert_eq!(ios[0].path(), TailscalePath::Relay);
    assert!(!ios[2].online);
    assert_eq!(ios[2].path(), TailscalePath::Unknown);
    assert_eq!(StreamPath::classify(Some(NetworkAddressKind::Tailnet), Some(phone.path())), StreamPath::TailscaleDirect);
    assert_eq!(StreamPath::classify(Some(NetworkAddressKind::Tailnet), Some(ios[0].path())), StreamPath::TailscaleRelay);
    assert_eq!(StreamPath::classify(Some(NetworkAddressKind::Tailnet), None), StreamPath::Tailscale);
    assert_eq!(StreamPath::classify(Some(NetworkAddressKind::Lan), None), StreamPath::Local);
}

#[test]
fn stopped_tailscale_and_garbage_are_tolerated() {
    let stopped = TailscaleStatus::parse(br#"{"BackendState":"Stopped","Peer":null}"#).expect("status document");
    assert!(!stopped.is_running());
    assert!(stopped.peers.is_empty());
    assert_eq!(TailscaleStatus::parse(b"failed to connect to local tailscaled"), None);
    assert_eq!(TailscaleStatus::parse(b"{}"), None);
}

// MARK: - Selection

fn service(name: &str) -> ReceiverTarget {
    ReceiverTarget::Service(name.to_owned())
}

#[test]
fn a_stored_receiver_bonjour_cannot_see_stays_the_target_while_its_tailnet_address_is_known() {
    let mut selection = ReceiverSelection::new(Some("iPhone 7KQ2"), "", 0.0);
    assert_eq!(selection.status(), &ReceiverSelectionStatus::Looking("iPhone 7KQ2".to_owned()));
    selection.update_remote_reachable(["iPhone 7KQ2"], 1.0);
    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2")));
    // Bonjour sees it, then loses it for good: still the target.
    selection.update_visible_services(["iPhone 7KQ2"], 2.0);
    selection.update_visible_services(Vec::<String>::new(), 3.0);
    selection.tick(30.0);
    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2")));
}

#[test]
fn automatic_mode_keeps_its_receiver_over_the_tailnet_and_picks_the_only_remote_one() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_remote_reachable(["iPhone 7KQ2"], 0.0);
    assert_eq!(
        selection.status(),
        &ReceiverSelectionStatus::Target { target: service("iPhone 7KQ2"), automatic: true }
    );
    selection.update_remote_reachable(["iPhone 7KQ2", "iPhone AB3C"], 1.0);
    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2"))); // stays
    selection.update_visible_services(["iPad 9XYZ", "iPhone 4FFF"], 2.0);
    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2")));
}

#[test]
fn a_chosen_host_wins_over_bonjour_receivers_and_picking_a_receiver_clears_it() {
    let mut selection = ReceiverSelection::new(Some("iPhone 7KQ2"), "", 0.0);
    selection.update_visible_services(["iPhone 7KQ2"], 0.0);
    selection.select_host(Some("test-phone-1"), 1.0);
    assert_eq!(
        selection.status(),
        &ReceiverSelectionStatus::Target { target: ReceiverTarget::Host("test-phone-1".to_owned()), automatic: false }
    );
    assert_eq!(selection.stored_selection(), None);
    selection.select(Some("iPhone 7KQ2"), 2.0);
    assert_eq!(selection.stored_host(), None);
    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2")));
}
