# M5: Swift Sender parity check and retirement

Decision 2026-12-03 (user): keep the C++ HAL driver (no Rust rewrite) and
retire the Swift macOS Sender app (`apple/mac-audio-bridge/Apps/Sender-macOS`)
after a parity check, closing the large gaps first. The Rust sender
(`crates/bridge-engine`, `suite send`) and the Tauri tray app (`apps/desktop`,
`apps/desktop-core`) take its place.

The work landed as a stack (#24, #28 and #29 merged):

| PR | What |
|---|---|
| #24 | The tray bundles, installs, updates and removes the driver; mediaremote-adapter bundled in the tray app |
| #28 | Automatic streaming with the bridge as the default output, volume keys, output switching (gaps a, b, c) |
| #29 | "Talk through iPhone", Mac side: the phone's mic into the driver's "iPhone Mic" (gap d); the phone side is #27 (M4.4) |
| this PR | Removes the Swift Sender app and updates this report |

## Read this first: what users lose

The four large gaps (automatic streaming, volume keys, output switching,
"Talk through iPhone") are closed by #28 and #29. What is still missing or
smaller than in the Swift Sender (follow-ups, see the end):

- **Permission warnings, App Nap, Internet quality, MagicDNS names, the
  address book**: closed in `suite-desktop-core` and shown by the native
  GPUI window (G2, stage 2); the Tauri window does not render them. See
  rows 9–11 and 16–18.
- **Window details**: closed in the GPUI window (tap rate, receiver count,
  stats JSONL switch; J1). The Tauri window still has none, and no tray
  menu item exists (see the GPUI report).
- **Media keys fallback** with the Accessibility permission is dropped; the
  adapter's `send` is used instead.
- **Phones see a new Mac once**: the tray's source id is new (no migration of
  the Swift app's id).

## Parity table

Status: **present**, **partial**, **missing** (follow-up), **dropped**
(on purpose), **closed (#n)** (was missing, done in that PR of the stack),
**in progress** (another branch is on it).

| # | Swift Sender feature | Tray / Rust | Where (Rust) | Note |
|---|---|---|---|---|
| 1 | Streams while "iPhone (Mac Audio Bridge)" is the default output; stops when it is not | **closed (#28)** | `apps/desktop-core/src/live_output.rs`, `bridge-engine/src/sender_output.rs` | Setting "Stream when the Mac's output is iPhone (Mac Audio Bridge)", on by default (macOS, driver installed). The control server and advertisement run in automatic mode; the capture opens only while streaming, as in Swift. Manual mode (toggle off) keeps the device picker and Start / Stop. |
| 2 | Volume keys: virtual device volume scalar + mute are the stream gain | **closed (#28)** | `crates/audio-io/src/macos_output.rs`, `sender_output_macos.rs` | While the bridge is the capture device, its volume scalar and mute are the gain; the phone's volume / mute and the tray's slider write the device and read it back. |
| 3 | "Use iPhone as output" | **closed (#28)** | `sender_control_output.rs`, `ui/app.js` | Button in the output card (automatic mode). |
| 4 | "Switch back to <previous output>", remembered across launches | **closed (#28)** | `output_restore.rs` (`OutputRestoreModel` port with its Swift tests), tray settings | The previous output is saved on window refresh and at stop, not on every change. |
| 5 | Phone Connect switches the Mac output to the bridge; Disconnect / Release restores it or pauses with "Resume streaming to iPhone"; "iPhone used by <Mac>" | **closed (#28)** | `sender_control_output.rs`, `sender_output.rs` | Restore falls back to the built-in output, then any other. "Resume streaming" and "used by" are in the output card. |
| 6 | Mac-side takeover: picking the bridge output sends `claim` to the phone | **closed (#28)** | `sender_control_output.rs`, `sender_takeover.rs` | A Mac-side switch to the bridge arms the 10 s claim; the phone's own Connect does not. |
| 7 | Phone remote control (volume, mute, quality, Internet quality, media), status heartbeat, "Controlled from <phone>" | present (label partial) | `sender_control.rs`, `sender_service.rs` | The window lists the connected phones instead of "Controlled from". |
| 8 | Receiver picker: Automatic, Bonjour receivers, Tailscale peers (online / offline), remembered tailnet receivers, "(not found)" | partial | `apps/desktop/ui/app.js`, `live.rs` | Automatic, Bonjour and "(not visible)" are there. Tailscale peers: **in progress** (W3). |
| 9 | Tailnet address book from phone hellos, kept across launches | **closed (G2)** | `sender_internet.rs`, `app.rs`, `settings.rs` | The book the sender learns is saved (`tailnetBook` in `desktop.json`, tailnet addresses only) on a poll and at Stop, and seeds the next start; a phone's own hello still wins. A seeded book makes a saved receiver reachable over the tailnet before its phone says hello. |
| 10 | LAN quality and a separate Internet quality picker | **closed (G2)** | `sender_control.rs` (`SetInternetQuality`), `app.rs`, `model.rs` | Saved (`internetQuality`), used at start, sent to a running sender (the phones hear it); a rung a phone picks is saved too; the window shows the profile line with the quality note while streaming. |
| 11 | Manual address: IP or host name (MagicDNS) | **closed (G2)** | `peers.rs` (`resolve_tailnet_name`) | A typed tailnet name (short or MagicDNS, any case, optional `:port`) is looked up in the `tailscale status` peer list, with no DNS query, and saved as the peer's address; other names are still refused. |
| 12 | Internet mode: WAN profile, LAN / Tailscale direct / relayed failover, data per session and per hour, quality note | partial | `live.rs`, `model.rs` | Failover, the path line and the data use are there; the profile line and the quality note are not shown. |
| 13 | Now Playing + artwork to the phones; media commands on the Mac | present | `now_playing_macos.rs`, `app.rs` | |
| 13a | Media keys fallback with the Accessibility permission and "Open Settings" | dropped (follow-up if needed) | `now_playing_macos.rs` | The Rust side falls back to the adapter's `send` instead of synthesized media keys; no Accessibility prompt. |
| 14 | "Talk through iPhone" microphone (micStart, Mic Feed device, status line, level meter) | **closed (#29)** | `sender_mic.rs`, `mic_engine.rs`, `mic_macos.rs`, `audio-io/src/macos_mic.rs`, `bridge-opus/src/voice.rs` | `MicLink` port (micState, micStart / micStop with the 2 s grace, phone switch), mic datagrams into a jitter buffer and the hidden Mic Feed device, a Phone mic section with status lines and a -60..0 dB meter. Senders never capture iPhone Mic or Mic Feed. The phone sends the mic from its Rust receiver session since #27 (same wire format, voice service class); a loopback test drives that `UdpReceiver::send_to_source` path against the sender service. |
| 15 | "Driver not installed" hint | **closed (#24)** | `apps/desktop-core/src/driver.rs`, `ui/app.js` | The Send tab shows the driver state with Install / Update / Remove. |
| 15a | Driver install / update / uninstall | **closed (#24)** | same | See "Driver" below. Swift never installed it: the Swift DMG had an "Install Driver.command", and checkouts use `scripts/install-driver.sh`. |
| 16 | Local Network permission denied: detected, with a hint | **closed (G2)** | `permissions.rs`, `app.rs` | A start that fails with `kDNSServiceErr_PolicyDenied` (-65570) shows a warning with a button to the System Settings pane; refused datagrams to a LAN phone add a hint. Not seen live (needs a denied grant). |
| 17 | System Audio Recording denied: all-zero capture for 3 s, with a warning | **closed (G2)** | `permissions.rs`, `live_output.rs` | Swift's rule: a stream capturing the bridge hears nothing audible for 3 s while an app has the bridge open (`DeviceIsRunningSomewhere`). An app can hold it open silently, so the warning is worded as a possibility and shown as attention, not a problem. Not seen live. |
| 18 | App Nap off while streaming (`beginActivity`, latency critical) | **closed (G2), unmeasured** | `app_nap.rs`, GPUI `ui/model.rs` | The GPUI app holds `NSProcessInfo` `beginActivity([.userInitiated, .latencyCritical])` while it sends or listens (its poll runs with the window closed). Not measured; the Tauri tray does not hold it. |
| 19 | Stats JSONL telemetry | **closed (J1)** in the GPUI window, CLI | `sender_service.rs`, `apps/cli/src/send.rs`, `live.rs`, GPUI Send inspector | `suite send --log-dir`; the window's "Stats log" switch writes `sender-stats.jsonl` and `sender-events.jsonl` in the log folder, read at the next start. No tray item (stateless menu). |
| 20 | Status lines (tap rate, packets/s, kB/s, link state, "Looking for receivers", "N receivers found") | **closed (J1)** in the GPUI window | `ui/app.js`, GPUI `view_model.rs` | Packets/s, kB/s, link and audio lines, why automatic mode is not streaming (#28), the receiver count ("Looking for receivers" / "N receivers found") and the tap rate (frames/s). The Tauri window has no tap rate or count. |
| 21 | Persistent source id, `_macaudiosrc._tcp` advertisement | present | `live.rs`, `apps/cli/src/identity.rs` | The id lives in `sender.conf`, not in the Swift app's defaults: phones see the tray as a new Mac once (no migration). |
| 22 | Quit; (no launch at login in Swift) | present | `apps/desktop/src/main.rs` | The tray adds Launch at login (LaunchAgent, off by default). |
| 23 | mediaremote-adapter bundled in the app | **closed (#24)** | `scripts/release-macos-tray.sh`, `now_playing_macos.rs` | Was found only in an installed "Mac Audio Bridge.app". Now `Contents/Frameworks/MediaRemoteAdapter.framework` + `Contents/Resources/mediaremote-adapter.pl` in "Audio Suite.app". The old app is still a fallback location. |
| 24 | First-run permissions (Local Network, System Audio Recording) | present | `apps/desktop/Info.plist` | Same usage strings; the tray also has the microphone one (an input device as source). Prompts are per signed binary, so the tray asks once even where the Swift app was allowed. |
| 25 | Per-receiver volume / quality | dropped | | Neither app has it: volume and quality are per stream (one receiver at a time). Per-app volume: **in progress** (W4). |
| 26 | Reconnect behaviour (keepalive liveness, Bonjour re-resolve, path failover) | present | `udp_sender.rs`, `receiver_path.rs`, `sender_internet.rs` | Ported and golden / loopback tested in M3. |
| 27 | Helper / agent processes | none in Swift | | The Swift app ran `/usr/bin/perl` with the adapter only (the tray does the same). No privileged helper: the tray uses the one-shot administrator prompt. |

The tray has what the Swift Sender lacked: a Receive tab (play another Mac
here), any input or output as the source, launch at login, a manual address
with a port, a media-control switch, tray icon states, and warnings for a
second sender on the control port and for refused datagrams.

## Driver: who installs it now (#24)

Before: the Swift release DMG (`scripts/release-sender.sh`, removed) shipped
the driver next to the app with an "Install Driver.command" (sudo in
Terminal). The app only said "Driver not installed - run
./scripts/install-driver.sh". The tray DMG had no driver at all.

Now:

- `scripts/release-macos-tray.sh` generates the Xcode project, builds the
  `Driver` and `MediaRemoteAdapter` schemes in Release (unsigned, source paths
  mapped), copies the driver to `Contents/Resources/MacAudioBridge.driver` and
  the adapter to `Contents/Frameworks` / `Contents/Resources`, signs the nested
  code before the app (hardened runtime, timestamp), and checks that the three
  are there and that no home path is in their binaries. Notarizing the app
  covers the nested driver.
- `apps/desktop-core/src/driver.rs`: `decide(installed, bundled)` gives
  **missing**, **outdated** (older, or of an unreadable version), **current**
  (same or newer: never downgraded) or **not bundled** (a development build).
  Versions are the driver target's `CFBundleShortVersionString` +
  `CFBundleVersion`, compared as numbers. The driver target has its own
  version in `project.yml` (0.7.0 / 7), so a Receiver version bump no longer
  means a driver reinstall (each install restarts coreaudiod).
- Install and update run one script through `osascript ... with administrator
  privileges` (the standard password / Touch ID prompt): `ditto` the bundled
  driver into a staging directory next to the target in
  `/Library/Audio/Plug-Ins/HAL`, `chown -R root:wheel` and `chmod -R go-w` it
  (`ditto` as root keeps the source's owner), drop the quarantine attribute,
  and only then replace the installed bundle with it (`rm -rf` + `mv`), then
  `killall coreaudiod`. A failed copy keeps the installed driver. Remove
  deletes the bundle and restarts coreaudiod. Cancel in the prompt changes
  nothing and is no error. Paths are quoted for the shell and for
  AppleScript; relative or multi-line paths are refused.
- The Tauri commands `get_driver`, `install_driver` and `remove_driver`
  (`apps/desktop/src/driver.rs`) never take the app core's lock, so the
  password prompt cannot freeze the window's polls or the tray's Stop and
  Quit; one action runs at a time.
- UI: a card at the top of the Send tab: "Audio driver not installed" with
  Install, "Audio driver update: a -> b" with Update, or "Audio driver
  <version>" with Remove (a second click within 4 s confirms). A development
  build with the driver installed shows nothing; without it, it says where to
  get it.
- Nothing installs on its own, at launch or otherwise.

Tests (`apps/desktop-core/src/driver/tests.rs`, 19, on macOS and Linux;
Windows skips them, the driver is macOS only) cover the version decision,
plist reading, the bundled driver lookup, the exact scripts and their
quoting, the osascript cancel and failure parsing, and the manager with a
fake prompt. Some tests run the real install and remove scripts with
`/bin/sh` on scratch directories (a no-op instead of `killall coreaudiod`):
install, an update that replaces the whole bundle, a failed copy that keeps
the installed driver (read-only directory), and removal.

On the dev Mac the driver was updated once for real during #24's smoke launch
(0.5.0 -> 0.7.0, clicked at the Mac), before the ownership fix: its files are
owned by the user. To correct it,
`sudo chown -R root:wheel /Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver`.
Since then nothing in this stack has installed or removed a driver.

## Removed (this PR)

- `apple/mac-audio-bridge/Apps/Sender-macOS` (sources, Info.plist,
  entitlements, icon), the `Sender` target and scheme in `project.yml`.
- `scripts/package-sender.sh` and `scripts/release-sender.sh` (Swift Sender
  zip and DMG; the second carried a signing identity and a notary profile name).
- The macOS icon from `scripts/icons/generate-app-icons.sh` and its
  branch in `render-icon.swift` (iOS only now; the iOS icon renders
  byte-identical).

Kept: `Packages/BridgeCore` (Receiver, compat), `Apps/Receiver-iOS`, `Driver`
and its scripts (`install-driver.sh`, `uninstall-driver.sh`,
`test-driver.sh`, `check-driver.sh`, the mic check scripts),
`ThirdParty/*` (libASPL, opus, mediaremote-adapter, a target with its own
scheme). The Sender-focused design docs under `apple/mac-audio-bridge/docs`
carry a "historical" note. Comments in the Rust port (`control_server.rs`,
`udp_sender.rs`, `sender_frames.rs`, `mic_engine.rs`, `macos_output.rs`), in
`Driver/Driver.cpp`, in `docs/research/mic-feasibility.md` and in the source
records of `docs/clean-room.md` still name the Swift files they were ported from or written against; those paths resolve in
the git history.

Compat: `tools/swift-golden` imports only `BridgeCore`; its sender golden
already re-created the Swift framing loop in the tool itself (only the
comment pointing at `Apps/Sender-macOS` changed). Neither `BridgeCore` nor
`ThirdParty` changed. A regeneration gives byte-identical data in both
fixtures; only their `generator` stamp moves, because the committed stamp was
already stale on `main` since #19 touched `ThirdParty`. The committed
fixtures are kept as they are, and `scripts/compat-check.sh` passes against
the same Swift reference as before.

CI (`apple-bridge` job, since #24): the driver host tests (`test-driver.sh`)
and unsigned Release builds of the `Driver` and `MediaRemoteAdapter` schemes.
CI never built the Swift Sender, so no step was removed.

## Gates (this PR, dev Mac)

- `cargo test --workspace`: 929 passed, 0 failed, 5 ignored (device tests
  that need the installed driver); `cargo clippy --workspace --all-targets
  -- -D warnings`: clean; `scripts/check-targets.sh`: OK.
- `scripts/compat-check.sh`: OK (fixture data identical, see above).
- `xcodegen generate`: targets Driver, MediaRemoteAdapter, Receiver; no
  Sender scheme left. Driver host tests (`scripts/test-driver.sh`): 17 tests,
  309 checks, 0 failures.
- No reference to the removed paths outside the historical notes and the
  port comments listed above.

## Follow-ups

1. Permission problems and App Nap: done in the core and the GPUI window
   (G2); check live with a denied grant, and measure a windowless stream.
2. ~~Window: a stats JSONL option, tap rate and receiver count.~~ Done in the GPUI window (J1); check the log files live after a real stream.

## Live test steps (with the user)

None of #24, #28 and #29 was tested live with a phone. Before starting:
quit the Swift Sender for good (the user's call). It and the tray would both
follow the default output, and phones list the tray as a new Mac once.

1. Driver and Now Playing: the steps in #24 (Update / Remove / Install through
   the prompt; ownership root:wheel; Now Playing without "Mac Audio
   Bridge.app").
2. Automatic streaming, volume keys and output switching: the steps in #28
   (toggle on by default, streams while the bridge is the default output,
   volume keys follow the phone's slider, "Switch back" / "Use iPhone as
   output", the phone's Connect / Disconnect, "used by" and "Resume
   streaming", toggle off for manual mode).
3. Talk through iPhone: the steps in #29 (a call app on "iPhone Mic (Mac
   Audio Bridge)" asks the phone for its mic, the Phone mic section shows the
   phone and a moving meter, "Mic: off" about 2 s after the call stops).
