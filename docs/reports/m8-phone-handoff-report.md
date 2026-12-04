# M8 phone handoff, report T3A: design, protocol version 2, the Mac side

Branch `m8-phone-handoff`, started from `main` at `cdb41bd` and rebased
onto `8235607` without conflicts. Clean-room: sources in
[clean-room.md](../clean-room.md), section "Phone handoff". Design and
protocol: [phone-handoff.md](../phone-handoff.md); the messages it adds to
the protocol are in its section 5.

Status: **the design, the protocol and the Mac side are done and tested
without hardware. Nothing ran against real Bluetooth or a real iPhone: the
iPhone side is T3B, and the live test of the Mac side needs the user.**

## Gates (this branch)

- `cargo test --workspace`: 1177 passed, 0 failed, 6 ignored (5 that were
  ignored before, and the phone simulator, which needs a running node). Of
  `peer-link`'s 159 tests, 43 are new here: the machine 17, the node 18,
  the loopback flow 1, messages 2, the connection's version check 2,
  device ids and the list 2, the hold-off registry 1. `suite-desktop-core`
  has 3 new tests and `suite-desktop-gpui` 1.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/check-targets.sh`: all ok. `peer-link` with `net` builds for the
  five targets, `aarch64-apple-ios` among them, so the protocol layer is
  ready for the iOS client; `peer-link`'s tests with `net,os-rng` are now
  checked on the host (new).
- `scripts/check-msrv.sh core`: ok (Rust 1.89).

## What T3A delivers

- **Design note** ([`docs/phone-handoff.md`](../phone-handoff.md)): what
  Apple's documentation allows on macOS and on iOS (section 2), the three
  layers (section 3), the flows (section 4), the protocol (section 5), the
  Mac state machine (section 6), security (section 7), failure modes
  (section 8), and the open live-test questions (section 9).
- **Protocol, peer-link version 2** (`crates/peer-link/src/message.rs`,
  `connection.rs`): eight messages (`DeviceList`, `Devices`, `ReleaseToMe`,
  `ReleaseReport`, `ConnectThere`, `DeviceEvent`, `DeviceWhere`,
  `DeviceThere`) and the reason `UnknownDevice`. Devices are named by an
  opaque id (`DeviceId`, `DeviceIds`, `DeviceEntry` in `device.rs`). A
  version 1 session carries none of them, in either direction; older
  phones and Macs keep working at version 1. Over a version 2 session no
  address crosses the wire at all: the exchange with which Macs learn
  where their devices are goes by the same opaque id (`DeviceWhere`/
  `DeviceThere`).
- **Mac side**:
  - `peer_link::handoff::phone::PhoneHandoff`: the state machine (release,
    hold-off with re-disconnect, window restart and cap, give-up rollback,
    take-back, late results of timed-out calls), sans I/O and clock-free.
  - `net::Runner` serves it per session: device list reads on a worker
    thread, id resolution, connection polls, deadlines; every device call
    runs under the device claim. `net::HoldOffs` keeps hold-offs across
    sessions, with the peer and the request that asked for them, so that a
    hold-off outlives a dropped link, a newer session can end it, and a
    report of the phone is served by whichever session receives it;
    `net::Node` records each request for the UI
    (`NodeSnapshot::phone_handoffs`).
  - `suite peer listen` serves the phone handoff too, and `suite peer
    pair` prints its port.
- **UI**: `PeersView::phone_activity` in `suite-desktop-core::handoff` (one
  line per request, from start to end) and one line in the GPUI Activity
  feed when a phone takes or returns headphones.
- **A "phone simulator"** for the live test (`crates/peer-link/tests/phone_simulator.rs`):
  an ignored test that pairs with a Mac over TCP and speaks the version 2
  messages. It is also the reference for T3B's Rust client.
  `scripts/check-targets.sh` now also checks `peer-link`'s tests with the
  features `net,os-rng`, so that the simulator and the phone-handoff tests
  keep compiling.

Not done on purpose: the Tauri tray window is not changed (it ignores the
new field of its view); the device list is pulled by the phone, not pushed;
the hold-off window is a `NodeConfig` field, not a user setting.

## Tests (no hardware)

- `peer-link`, the machine (`handoff/phone/tests.rs`, 17 tests on a virtual
  clock): release and report; re-disconnect when the device comes back
  (and not while a call runs); window restart and hard cap; a disconnect
  that hangs (timeout, late success reconnects, a report meanwhile wins, a
  late failure changes nothing); release refused (not here, Bluetooth
  error); give-up report (rollback, failed reconnect, late reconnect);
  report during a re-disconnect; a re-disconnect that hangs or fails; take
  back (ok, not paired, refused, unknown, timeout with a late success);
  take-back ends a hold-off; one request per device; reports for other
  requests; another handoff or session ends a hold-off; the peer is told by
  opaque id; a rollback resumed on another session connects and reports.
- `peer-link`, messages and connection: round trips, bounds of a device
  list, what an event must carry, the version of each message, a version 1
  session carries no version 2 message in either direction, a version 2
  session does. `HoldOffs`: one session at a time, any session may end
  one.
- `peer-link`, `DeviceIds`: stable per pair, other ids for another pair,
  resolution by enumeration, text form; the list is sorted, bounded and
  never shows an address.
- `peer-link`, `net::node` (a node with fake devices and a raw "phone"
  link over the in-memory transport, 18 tests): the list by opaque id
  without addresses; a release with two returns and a report; a hold-off
  that ends by itself; a give-up report with and without a reconnect; a
  take-back, an unknown id, a not-paired device; a release of a device that
  is not here; only a paired phone gets to ask (a stranger gets no session,
  a version 1 phone cannot send the message); a report must name its
  request and its device; a request sent twice under the same id is busy
  and the first one's record is untouched; a second release during a
  hold-off is busy,
  whichever session asks; a hold-off outlives its
  session and a new request supersedes it; a give-up report on the new
  session reconnects the device and a got report ends the hold-off as
  moved; a re-disconnect that is running holds the device claim; a
  reconnect that waits for that claim runs once it is free, and one that
  waits past its deadline is reported `Nowhere` and never runs; a
  Mac-to-Mac handoff ends a phone hold-off, also over a version 1 link.
  The phone helper fails on any `DeviceQuery`: a version 2 session must
  not carry an address.
- `peer-link`, `net::flows`: list, release, report and take-back over
  loopback TCP through `serve`.
- `suite-desktop-core`: one line per request, every end reported as what it
  is, at most five lines.
- `suite-desktop-gpui`: the Activity feed gets one line when a phone takes
  or returns headphones, none while it runs, none again for a corrected
  outcome or a later poll.

## What T3B adds

### The iPhone as a peer (Rust, in `crates/peer-link` and `crates/suite-ffi`)

Everything is public API of `peer-link` with the features `net` and
`os-rng` (both already compile for `aarch64-apple-ios`, checked by
`scripts/check-targets.sh`). `crates/peer-link/tests/phone_simulator.rs`
does exactly these steps and can be copied.

| Step | Types and calls |
|---|---|
| Identity and keys on iOS | `peer_link::KeyStore` (`crates/peer-link/src/store.rs`): implement it over the iOS keychain; a record is stored as `PeerRecord::to_bytes()` and read with `PeerRecord::from_bytes()`; `peer_link::store::local_id_or_create(&store, &mut OsEntropy)` gives the phone's `PeerId`. Tests use `MemoryKeyStore`. |
| Randomness | `peer_link::OsEntropy` (feature `os-rng`); `peer_link::net::EntropyFactory` / `BoxedEntropy` to hand one to `Link`. |
| Find the Mac | `peer_link::discovery::{parse_announcement, PeerAnnouncement, PEER_SERVICE_TYPE}` over a `discovery::Discovery` browse of `_audiosuite-peer._tcp`; `PeerAnnouncement::{id, version, pairing, addresses, port}`. The TXT record is a hint only; the session proves identity. |
| Pair (the Mac shows a code) | `peer_link::connection::LocalPeer::new(id, name)`, `peer_link::Mode::PairInitiator { code: OneTimeCode::parse("123456")? }`, `peer_link::net::Link::connect(&socket_addrs, local, mode, entropy)?`, `link.establish(Duration::from_secs(10))?` → `(PeerRecord, paired)`; save the record with `KeyStore::put_peer`. |
| Open a session | `Mode::SessionInitiator { expected: record }`, then `establish`; `link.version()` is the negotiated version (`peer_link::message::PHONE_HANDOFF_VERSION` is the first that has the phone handoff). Below it, the phone says the Mac needs an update and sends nothing of the following. |
| Send | `peer_link::Message::{DeviceList, ReleaseToMe { id, device }, ReleaseReport { id, device, got }, ConnectThere { id, device }}`; ids are `peer_link::HandoffId([u8; 16])` from the OS RNG, devices `peer_link::DeviceId` as the Mac lists them. |
| Receive | `link.recv(timeout)` → `Message::Devices { problem, devices: Vec<DeviceEntry> }`, `Message::DeviceEvent { id, device, event: DeviceEvent, reason }`. |
| Answer | `Message::DeviceWhere { device }` with `Message::DeviceThere { device, paired: false, connected: false }` (a phone has no devices) and `Message::Ping { token }` with `Message::Pong { token }`; the Mac drops a silent link after 15 s. No message of a version 2 session carries an address. |
| Events to act on | `DeviceEvent::Released` (the Mac let go: start layers 2 and 3), `KeptAway` (it came back to the Mac and was sent away again), `HoldOffEnded` (final: the Mac no longer keeps it away), `BackOnMac` and `Nowhere` (final, after `got: false`), `Connected` (final, answer to a take-back), `Failed(reason)` (final). |
| Tests on the phone side | `peer_link::net::{memory_pair, Transport}` and `peer_link::entropy::TestEntropy` (feature `test-support`) for an in-memory Mac; `peer_link::device::FakeDevices` to stand in for the Mac's Bluetooth. |
| Bindings | `crates/suite-ffi` (UniFFI 0.33, `scripts/build-suitecore.sh` builds the XCFramework for `aarch64-apple-ios` and `aarch64-apple-ios-sim`): a client object with list, release, report and take-back, and an event callback for `Devices` and `DeviceEvent`. |

The session should be owned by a long-lived object on a thread of its own
(the Mac's side is `net::Node`; the phone needs only the client half:
keep the link, answer pings, reconnect when it drops). A link is closed by
the Mac after 15 s of silence, which happens when iOS suspends the app.

### The iOS app (`apple/mac-audio-bridge/Apps/Receiver-iOS`, Swift)

- The screen: the list from `Devices` (audio devices first), **Move to
  iPhone**, **Back on the Mac**, and the result from the events and the
  route watch.
- Layer 2: a `CBCentralManager`, the one-time picker that stores
  `(DeviceId → CBPeripheral)` for the app, and
  `connect(_:options: [.enableTransportBridging: true])` on a move.
- Layer 3: `AVAudioSession.routeChangeNotification` with
  `currentRoute.outputs` (a Bluetooth port whose name is the device's),
  and the hint: Settings (`UIApplication.openSettingsURLString`) and, if
  live-test item P7 says so, `AVRoutePickerView`.
- `ReleaseReport`: `got: true` when the route appears, `got: false` when
  the user gives up.
- Finding the Mac by Bonjour needs, on iOS, `_audiosuite-peer._tcp` under
  `NSBonjourServices` in the app's `Info.plist` and the local network
  permission. [Likely, recalled; the Mac app's `Info.plist` has the same
  entry]

Nothing on the Mac needs to change for T3B, apart from what the live test
turns up.

## Live-test checklist (Mac side)

Read first:

- **Dry run** keeps every device where it is: `AUDIO_SUITE_PEER_DRY_RUN=1`
  in the environment of the Mac app, or `--dry-run` of `suite peer listen`.
  The protocol runs as with real devices; only the Bluetooth calls are
  recorded instead of made. Start with it.
- The simulator (below) is the "phone" until T3B. It prints names and
  opaque ids only. `PHONE_SIM_DIR` holds the simulator's identity and
  pairing key in plain files: use a private directory (a `mktemp -d`) and
  delete it afterwards.
- Commands, in a shell at the repository root:

  ```bash
  export PHONE_SIM_DIR=$(mktemp -d)   # once: the simulator's identity and pairing key
  sim() { cargo test -p peer-link --features net,os-rng --test phone_simulator -- --ignored --nocapture; }
  PHONE_SIM_ADDRESS=127.0.0.1:<port> PHONE_SIM_CODE=<code> sim   # pair; the Mac ran `suite peer pair`
  # with `suite peer listen --dry-run --port 50500` running on the Mac:
  PHONE_SIM_ADDRESS=127.0.0.1:50500 sim                            # list only
  PHONE_SIM_ADDRESS=127.0.0.1:50500 PHONE_SIM_RELEASE=<id> sim     # move to the phone
  PHONE_SIM_ADDRESS=127.0.0.1:50500 PHONE_SIM_CONNECT=<id> sim     # back on the Mac
  ```

  The Mac app shares the keychain identity of `suite peer`, so a simulator
  paired with `suite peer pair` is paired with the app too; only one of
  them should listen at a time. The app's port is what Bonjour advertises:
  `dns-sd -L "<Mac name>" _audiosuite-peer._tcp` prints "can be reached
  at <host>:<port>".

### With the simulator (no iPhone needed)

| # | Step | Expected result |
|---|---|---|
| M1 | Mac: `suite peer pair`; simulator with `PHONE_SIM_CODE` | "paired with \"<Mac>\""; `suite peer list` on the Mac shows the simulator as a paired computer |
| M2 | Mac: `suite peer listen --dry-run --port 50500`; simulator (list only) | the Mac's paired devices with name, kind and connected state; no address anywhere in the output |
| M3 | Dry run, `PHONE_SIM_RELEASE=<id>` of a connected device, `PHONE_SIM_REPORT=got` | `event Released` at once, then `event KeptAway` about every 0.5 s (a dry run does not disconnect, so the device "comes back" at every poll), then "reported: the phone has the device" and nothing more |
| M4 | Dry run, `PHONE_SIM_RELEASE=<id>` without a report, `PHONE_SIM_SECONDS=130` | `Released`, then `KeptAway` about every 0.5 s for two minutes, then `event HoldOffEnded`; nothing after it. (With real devices the window is 30 s since the last return; in a dry run the device "returns" at every poll, so the hold-off runs to its cap of four windows.) |
| M5 | Dry run, `PHONE_SIM_RELEASE=<id>` of a device that is not connected | `event Failed ... not connected there`; nothing else |
| M6 | Dry run, `PHONE_SIM_CONNECT=<id>` of a paired device | `event Connected` (a dry run answers as the real call would); a device not paired with the Mac: `Failed ... not paired` |
| M7 | Dry run, `PHONE_SIM_CONNECT` with 32 zeros as the id | `event Failed ... no paired device has that id`; the Mac's devices are untouched |
| M8 | Mac app (GUI) with `AUDIO_SUITE_PEER_DRY_RUN=1`, "Move Bluetooth devices" on, `suite peer listen` stopped; the simulator (paired in M1) against the app's port; repeat M3 and M6 | **needs the GUI app, so the user runs it**: after M3 the Activity feed has one line "Test Headphones moved to Phone simulator" (with a report) or "… released for Phone simulator" (without); after M6 one line "…: back on this Mac"; while a request runs there is no line, and the line does not repeat |
| M9 | While M4 runs (hold-off on): a second simulator process with `PHONE_SIM_RELEASE=<same device>`; then one with `PHONE_SIM_CONNECT=<same device>` | the release gets `event Failed … busy with another handoff` and the first hold-off goes on (the first simulator's link is closed by the Mac, since the newer session replaces it); the take-back gets `Connected` and the device stays "connected" on the Mac. In the app's Activity feed: "Test Headphones no longer kept off this Mac", then "Test Headphones: back on this Mac" |
| M10 | An unpaired phone (a simulator with a fresh, empty `PHONE_SIM_DIR` and no code to pair) | it has no key and gets no session; `suite peer listen` on the Mac logs nothing. Covered by the unit test `only_a_paired_phone_gets_to_ask`; there is no command to try by hand |
| M11 | Dry run: start a release as in M3 (without a report), note the request id printed with `event Released`, stop that simulator with Ctrl-C while the hold-off runs; then `PHONE_SIM_RELEASE=<same device> PHONE_SIM_REPORT_FOR=<that request id> PHONE_SIM_REPORT=gave-up sim` | the new session gets `event BackOnMac` (the Mac reconnects the device from there), then nothing: the old session's hold-off is over. With `PHONE_SIM_REPORT=got`: no event, and in the app's Activity feed the line reads "moved to Phone simulator" |

### With real devices (no dry run; headphones paired with the Mac)

| # | Step | Expected result | Answers |
|---|---|---|---|
| R1 | `suite peer listen --port 50500` (no `--dry-run`); headphones connected to the Mac; `PHONE_SIM_RELEASE=<id>` without a report | the Mac disconnects them at once (`Released`); watch where they go and whether `KeptAway` comes (they paged the Mac again) | P1, P2 |
| R2 | After R1: wait for `HoldOffEnded`, then switch the headphones off and on | they connect to the Mac again (nothing keeps them away any more) | P2 |
| R3 | `PHONE_SIM_RELEASE=<id> PHONE_SIM_REPORT=gave-up PHONE_SIM_REPORT_AFTER_MS=1000` | `Released`, then `BackOnMac` and the headphones are on the Mac again; the Mac's audio route: does it switch back by itself? | P4 |
| R4 | R3 with headphones that are switched off right after `Released` | `Nowhere` (the reconnect fails); after switching them on they are on the Mac or nowhere, as the model behaves | P1 |
| R5 | Headphones connected to an iPhone by hand (Settings > Bluetooth); `PHONE_SIM_CONNECT=<id>` | `Connected`: the Mac paged them. Did they leave the iPhone (single-point) or stay on both (multipoint)? Is the Mac's audio on them? | P3, P4 |
| R6 | R5 with headphones that are paired with the Mac but refuse the page (off, or out of range) | `Failed ... the Bluetooth call failed` after the page timeout | P3 |
| R7 | Mac app (GUI), repeat R1 and R5 with the simulator paired to the app | the Activity feed gets one line per request, as in M8 | — |

### With the iPhone (waits for T3B)

| # | Step | Expected result | Answers |
|---|---|---|---|
| T1 | Pair the iPhone with the Mac from the app (the Mac shows a code) | paired; the Mac lists the iPhone under its computers | — |
| T2 | The app lists the Mac's devices | same as M2 | — |
| T3 | Move to iPhone, headphones without an LE link (layers 1 and 3) | the Mac disconnects them, they connect to the iPhone, the app reports moved; the Mac's Activity line says moved | P1, P2 |
| T4 | Move to iPhone with the LE link picked once (layer 2) | the app connects over LE and iOS pages them; how long does it take? For which headphones does it fail? | P5 |
| T5 | Headphones that do not come (switched off): the hint | the hint appears after a few seconds; one tap opens Settings (or the route picker); connecting them there ends the move as moved | P6, P7 |
| T6 | Give up in the app | the Mac reconnects them; the app says back on the Mac, or connected nowhere | P4 |
| T7 | Back on the Mac | as R5, started from the phone | P3 |
| T8 | Lock the phone right after the tap | the move still completes: the Mac's hold-off runs its window although the session is gone; when the app returns it shows the truth. Give up in the app after such a drop: the headphones are reconnected to the Mac although the release's session is gone | — |
| T9 | With the Mac streaming to the phone, and with it not streaming | same behaviour | — |
| T10 | On the Mac, start a Mac-to-Mac handoff of the device during the phone's hold-off | the handoff wins; the phone gets `HoldOffEnded`; the device is not sent away again | — |
| T11 | An iPhone whose app still speaks version 1 (an old build) | no phone handoff; the app says the Mac needs an update; Mac-to-Mac handoffs keep working | — |

## Risks and known limits

- **What the headphones do is the open part.** The Mac does what it can
  (release, keep away, page on request); whether a given model goes to
  the phone, comes back, or accepts the page is measured in R1 to R6 and
  T3 to T7.
- **A hung Bluetooth call blocks the device** for other handoffs until it
  returns (a release gets 8 s, a connect 15 s, then it is reported as
  failed; the call itself cannot be stopped).
- **Dry-run hold-off** re-disconnects at every poll, because the device
  stays connected: since every return restarts the window, a dry-run
  hold-off runs to its cap (four windows, two minutes) and records about
  240 calls. Harmless, but it is what M3 and M4 show.
- **Two sessions, one device.** The Mac keeps one session per peer; a newer
  one replaces the older. A hold-off of the replaced session runs on until
  its window ends or a newer request ends it; a report of the phone is
  served by the session that receives it. A device call that is already
  running cannot be stopped: a request that arrives meanwhile is refused
  `busy`, and a phone call that needs the device waits for it.
