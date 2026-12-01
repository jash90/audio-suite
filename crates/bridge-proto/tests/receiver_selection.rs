//! Port of `ReceiverSelectionTests.swift` (ReceiverSelection, ReceiverLiveness
//! and ReceiverService suites).

use bridge_proto::selection::{
    LivenessDecision, LivenessState, RandomSource, ReceiverLiveness, ReceiverSelection, ReceiverSelectionStatus,
    ReceiverService, ReceiverTarget,
};

fn service(name: &str) -> ReceiverTarget {
    ReceiverTarget::Service(name.to_owned())
}

fn host(name: &str) -> ReceiverTarget {
    ReceiverTarget::Host(name.to_owned())
}

fn target(target: ReceiverTarget, automatic: bool) -> ReceiverSelectionStatus {
    ReceiverSelectionStatus::Target { target, automatic }
}

fn looking(name: &str) -> ReceiverSelectionStatus {
    ReceiverSelectionStatus::Looking(name.to_owned())
}

const NONE: [&str; 0] = [];

// MARK: - ReceiverSelectionTests

#[test]
fn a_single_visible_receiver_is_picked_automatically() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &ReceiverSelectionStatus::NoReceiver);

    selection.update_visible_services(["iPhone 7KQ2"], 1.0);

    assert_eq!(selection.target(), Some(&service("iPhone 7KQ2")));
    assert_eq!(selection.status(), &target(service("iPhone 7KQ2"), true));
}

#[test]
fn several_receivers_and_no_selection_ask_the_user_to_choose() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_visible_services(["iPhone B", "iPhone A", "iPhone A"], 0.0);

    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &ReceiverSelectionStatus::ChooseReceiver { count: 2 });
    assert_eq!(selection.visible_services(), ["iPhone A", "iPhone B"]);
}

#[test]
fn the_automatic_pick_stays_put_when_a_second_receiver_appears() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);
    selection.update_visible_services(["iPhone A", "iPhone B"], 1.0);

    assert_eq!(selection.target(), Some(&service("iPhone A")));
}

#[test]
fn a_stored_selection_wins_over_the_automatic_pick_and_the_manual_host() {
    let mut selection = ReceiverSelection::new(Some("iPhone B"), "192.168.1.151", 0.0);
    selection.update_visible_services(["iPhone A", "iPhone B"], 0.0);
    assert_eq!(selection.target(), Some(&service("iPhone B")));
    assert_eq!(selection.status(), &target(service("iPhone B"), false));

    // Even when another receiver is the only visible one, the stored
    // selection is looked for, never silently replaced.
    selection.update_visible_services(["iPhone A"], 10.0);
    selection.tick(20.0);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &looking("iPhone B"));
}

#[test]
fn picking_a_receiver_overrides_the_automatic_one_and_none_returns_to_automatic() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_visible_services(["iPhone A", "iPhone B"], 0.0);
    selection.select(Some("iPhone B"), 1.0);
    assert_eq!(selection.target(), Some(&service("iPhone B")));

    selection.select(None, 2.0);
    assert_eq!(selection.status(), &ReceiverSelectionStatus::ChooseReceiver { count: 2 });
    selection.select(Some(""), 3.0);
    assert_eq!(selection.stored_selection(), None);
}

#[test]
fn a_selection_that_disappears_turns_into_looking_after_the_grace() {
    let mut selection = ReceiverSelection::new(Some("iPhone A"), "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));

    selection.update_visible_services(NONE, 10.0);
    // Within the grace: target kept (stream keeps running).
    assert_eq!(selection.target(), Some(&service("iPhone A")));
    selection.tick(11.5);
    assert_eq!(selection.target(), Some(&service("iPhone A")));

    selection.tick(12.0);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &looking("iPhone A"));
}

#[test]
fn a_stored_selection_not_visible_at_launch_is_looked_for() {
    let selection = ReceiverSelection::new(Some("iPhone A"), "", 0.0);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &looking("iPhone A"));
}

#[test]
fn a_looked_for_selection_resumes_as_soon_as_it_reappears() {
    let mut selection = ReceiverSelection::new(Some("iPhone A"), "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);
    selection.update_visible_services(NONE, 1.0);
    selection.tick(10.0);
    assert_eq!(selection.status(), &looking("iPhone A"));

    selection.update_visible_services(["iPhone A"], 11.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
    assert_eq!(selection.status(), &target(service("iPhone A"), false));

    // The grace restarts from scratch on the next loss.
    selection.update_visible_services(NONE, 30.0);
    selection.tick(31.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
}

#[test]
fn receiver_app_restart_within_the_grace_keeps_the_target() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);

    // Old listener cancelled → service removed; new listener → re-added.
    selection.update_visible_services(NONE, 5.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
    selection.update_visible_services(["iPhone A"], 5.8);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
    assert_eq!(selection.status(), &target(service("iPhone A"), true));

    // A later, unrelated loss gets the full grace again.
    selection.update_visible_services(NONE, 20.0);
    selection.tick(21.9);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
}

#[test]
fn an_automatic_receiver_that_is_gone_for_good_falls_back_to_nothing() {
    let mut selection = ReceiverSelection::new(None, "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);
    selection.update_visible_services(NONE, 1.0);
    selection.tick(3.5);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &ReceiverSelectionStatus::NoReceiver);
}

#[test]
fn manual_host_is_the_fallback_when_no_service_is_selected() {
    let mut selection = ReceiverSelection::new(None, " 192.168.1.171 ", 0.0);
    assert_eq!(selection.target(), Some(&host("192.168.1.171")));
    assert_eq!(selection.status(), &target(host("192.168.1.171"), false));

    // Several receivers and no choice: the manual host still applies.
    selection.update_visible_services(["iPhone A", "iPhone B"], 1.0);
    assert_eq!(selection.target(), Some(&host("192.168.1.171")));

    // A single discovered receiver is a selected (automatic) service.
    selection.update_visible_services(["iPhone A"], 2.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));

    // Clearing the manual host with nothing selectable → no target.
    selection.update_visible_services(["iPhone A", "iPhone B"], 3.0);
    selection.select(None, 3.0);
    selection.set_manual_host("", 4.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));
    selection.update_visible_services(NONE, 5.0);
    selection.tick(10.0);
    assert_eq!(selection.target(), None);
}

#[test]
fn a_stored_selection_that_is_missing_never_falls_back_to_the_manual_host() {
    let selection = ReceiverSelection::new(Some("iPhone A"), "192.168.1.151", 0.0);
    assert_eq!(selection.target(), None);
    assert_eq!(selection.status(), &looking("iPhone A"));
}

#[test]
fn display_names_cover_both_target_kinds() {
    assert_eq!(service("iPhone A").display_name(), "iPhone A");
    assert_eq!(host("10.0.0.2").display_name(), "10.0.0.2");
}

// MARK: - ReceiverLivenessTests

#[test]
fn keepalives_arriving_mean_alive() {
    let (state, decision) = ReceiverLiveness::assess(60.0, true, Some(0.02), Some(0.01));
    assert_eq!(state, LivenessState::Alive);
    assert_eq!(decision, LivenessDecision::Keep);
}

#[test]
fn no_keepalive_for_3_s_while_sending_forces_a_reconnect() {
    let early = ReceiverLiveness::assess(60.0, true, Some(2.9), Some(2.9));
    assert_eq!(early.1, LivenessDecision::Keep);
    assert_eq!(early.0, LivenessState::Alive);

    let timed_out = ReceiverLiveness::assess(60.0, true, Some(3.0), Some(3.0));
    assert_eq!(timed_out.0, LivenessState::NoResponse);
    assert_eq!(timed_out.1, LivenessDecision::Reconnect);
}

#[test]
fn a_fresh_connection_gets_the_full_timeout_before_the_first_keepalive() {
    let result = ReceiverLiveness::assess(1.0, true, None, Some(1.0));
    assert_eq!(result.0, LivenessState::Connecting);
    assert_eq!(result.1, LivenessDecision::Keep);

    let never = ReceiverLiveness::assess(3.2, true, None, Some(3.1));
    assert_eq!(never.1, LivenessDecision::Reconnect);
}

#[test]
fn nothing_sent_is_idle_never_a_timeout() {
    let result = ReceiverLiveness::assess(600.0, true, Some(300.0), None);
    assert_eq!(result.0, LivenessState::Idle);
    assert_eq!(result.1, LivenessDecision::Keep);
}

#[test]
fn sending_resumes_after_idle_connecting_until_the_first_keepalive() {
    let result = ReceiverLiveness::assess(600.0, true, Some(300.0), Some(0.5));
    assert_eq!(result.0, LivenessState::Connecting);
    assert_eq!(result.1, LivenessDecision::Keep);
}

#[test]
fn a_connection_that_never_becomes_ready_is_retried_every_timeout() {
    let early = ReceiverLiveness::assess(2.0, false, None, None);
    assert_eq!(early, (LivenessState::Connecting, LivenessDecision::Keep));

    let stuck = ReceiverLiveness::assess(3.0, false, None, None);
    assert_eq!(stuck, (LivenessState::NoResponse, LivenessDecision::Reconnect));
}

#[test]
fn receiver_restart_then_new_address_selection_keeps_target_liveness_recreates_connection() {
    // Service briefly re-registered (receiver relaunched on a new DHCP
    // address): the selection keeps the same target...
    let mut selection = ReceiverSelection::new(Some("iPhone A"), "", 0.0);
    selection.update_visible_services(["iPhone A"], 0.0);
    selection.update_visible_services(NONE, 100.0);
    selection.update_visible_services(["iPhone A"], 101.0);
    assert_eq!(selection.target(), Some(&service("iPhone A")));

    // ...while the old connection's datagrams go to the old address, so no
    // keepalive comes back and liveness asks for a fresh connection.
    let assessment = ReceiverLiveness::assess(104.0, true, Some(4.0), Some(3.98));
    assert_eq!(assessment.1, LivenessDecision::Reconnect);

    // The new connection starts from zero and gets its own timeout.
    let fresh = ReceiverLiveness::assess(0.5, true, None, Some(0.49));
    assert_eq!(fresh.1, LivenessDecision::Keep);
}

// MARK: - ReceiverServiceTests

#[test]
fn service_name_is_device_name_plus_suffix() {
    assert_eq!(ReceiverService::service_name("iPhone", "7KQ2"), "iPhone 7KQ2");
    assert_eq!(ReceiverService::service_name("  ", "7KQ2"), "iPhone 7KQ2");
}

#[test]
fn long_names_are_trimmed_to_the_63_byte_dns_sd_limit() {
    let long = "ż".repeat(60);
    let name = ReceiverService::service_name(&long, "7KQ2");
    assert!(name.len() <= ReceiverService::MAX_NAME_BYTES);
    assert!(name.ends_with(" 7KQ2"));
}

/// SplitMix64: reproducible randomness for the suffix test.
struct SeededGenerator {
    state: u64,
}

impl RandomSource for SeededGenerator {
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[test]
fn suffixes_are_valid_and_deterministic_for_a_seeded_generator() {
    let mut generator = SeededGenerator { state: 42 };
    let first = ReceiverService::make_suffix(&mut generator);
    assert!(ReceiverService::is_valid_suffix(&first));
    // Swift's `makeSuffix()` uses the system generator; randomness is
    // injected here, so a second seeded generator stands in for it.
    let mut other = SeededGenerator { state: 7 };
    assert!(ReceiverService::is_valid_suffix(&ReceiverService::make_suffix(&mut other)));
    assert!(!ReceiverService::is_valid_suffix("0O1I"));
    assert!(!ReceiverService::is_valid_suffix("ABC"));
    // Added: the values Swift's `randomElement(using:)` yields for the same
    // seed (checked with swiftc), so a seeded suffix matches across ports.
    assert_eq!(first, "R6AC");
    assert_eq!(ReceiverService::make_suffix(&mut generator), "3V8T");
}

#[test]
fn only_protocol_version_4_or_a_not_yet_known_txt_is_compatible() {
    assert!(ReceiverService::is_compatible(Some("4")));
    assert!(ReceiverService::is_compatible(None));
    assert!(!ReceiverService::is_compatible(Some("1"))); // 10 ms single-frame datagrams
    assert!(!ReceiverService::is_compatible(Some("2"))); // no source tag
    assert!(!ReceiverService::is_compatible(Some("3"))); // one primary per datagram, no profile
    assert!(!ReceiverService::is_compatible(Some("5")));
}

/// Rust-only: the name is shortened by whole grapheme clusters, like Swift's
/// `String.removeLast()`, so a flag emoji or a combining accent at the cut is
/// never split.
#[test]
fn trimming_never_splits_a_grapheme_cluster() {
    use bridge_proto::selection::ReceiverService;
    // 56 ASCII bytes + a family emoji (25 bytes, one cluster): only 58 bytes
    // fit before " ABCD", so the whole cluster goes.
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let name = ReceiverService::service_name(&format!("{}{family}", "a".repeat(56)), "ABCD");
    assert_eq!(name, format!("{} ABCD", "a".repeat(56)));
    let accented = ReceiverService::service_name(&format!("{}e\u{301}", "b".repeat(57)), "ABCD");
    assert_eq!(accented, format!("{} ABCD", "b".repeat(57)));
}
