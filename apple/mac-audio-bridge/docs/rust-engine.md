# Rust playback engine

The iOS receiver plays through the Rust engine of this repository
(`crates/suite-ffi`, wrapped as the SwiftPM package `apple/SuiteCore`). It is the
only playback engine. The Swift engine (`SwiftPlaybackEngine`, the app's
`UDPReceiver`) and the debug switch between the two were removed in M4.4; the git
history keeps them. BridgeCore keeps its Swift jitter buffer, playout reader and
their tests: the Mac sender's mic path and the Rust compatibility checks
(`scripts/compat-check.sh`) still use them.

## How it is wired

- `PlaybackEngine` (`Apps/Receiver-iOS/Audio/PlaybackEngine.swift`) is what
  `AudioOutput` plays: the `AVAudioSourceNode` render block plus restart, fade-out
  and the playout counters. It keeps SuiteCore out of `AudioOutput` and
  `PlaybackController`: SuiteCore shares type names with BridgeCore
  (`StreamQuality`, `StreamProfile`, `StreamPath`), so only
  `RustPlaybackEngine.swift` imports it.
- `RustPlaybackEngine` (`RustPlaybackEngine.swift`): SuiteCore's `Receiver` owns the
  UDP socket, the source gate, the jitter buffer and the decoder. The render block
  calls `suite_ffi_render` with the renderer's handle. No UniFFI call runs on the
  audio thread.
- The session starts in `ReceiverModel.start()`, not when the model is created.
  If the start fails (no UDP port could be bound), the app shows the failure (the
  model's `.failed` phase) instead of crashing. Until the start, the render block
  plays silence and every reading is zero. The gate, the expensive-path flag and
  the latency mode set before the start apply when it starts.
- Swift keeps the rest:
  - the audio session and `AVAudioEngine` (`AudioOutput`);
  - interruption, route, media-services and audio focus handling
    (`PlaybackController`, `AudioFocusPolicy`): yielding to other apps, the
    Resume control, and pausing / playing the Mac. On resume, `AudioOutput.start`
    calls `restart()`, which drops the audio buffered while yielded.
  - the watchdog. The Rust session runs with `watchdog: false`, and the app's
    `PlaybackWatchdog` reads the Rust counters; it is reset on resume.
  - the control connections to the Macs and the source arbiter (`SourcesModel`);
    the session runs with `source: .none`.
  - the phone mic's capture and encoding (`MicrophoneModel`, `MicSender`).
- The app registers `_macaudiobridge._udp` on the session's port with
  `DNSServiceRegister` (`RustServiceAdvertiser`), retrying a failed registration.

### Sources, gate and mic (M4.4)

SuiteCore used to keep the first Mac it heard for good. Its gate locked onto the
first source tag, and nothing could reopen it. The session now exposes what the
Swift `UDPReceiver` gave `SourcesModel`:

| Swift (`RustPlaybackEngine`) | SuiteCore `Receiver` | Purpose |
|---|---|---|
| `setGateMode(_:)` | `set_gate_mode(GateMode)` | The arbiter's `gateMode`: the Mac the user picks plays; the gate reopens (`AdoptAny`, minus the excluded Macs) when that Mac leaves. |
| `onSourceAdopted` | event `SourceAdopted { tag }` | The open gate adopted a stream by itself; the arbiter decides what it means. Delivered on the session's event thread; `SourcesModel` hops to the main actor. |
| `setExpensivePath(_:)` | `set_expensive_path(bool)` | Cellular / hotspot: the keepalives ask the Mac for the WAN profile. |
| `sendMic(_:toSource:)` | `send_mic(datagrams, source_tag)` | The mic's datagrams go back on the flow of the Mac with that tag, from the session's own socket, as the keepalives do. |
| `profile` | `stream_profile()` | The profile the mic encoder follows. |
| `secondsSinceLastAudio()` | `seconds_since_last_audio()` | Lets an adopted unknown stream go after 3 s of silence. |
| `onSocketRebound` | event `SocketRebound { port }` | The UDP socket died and the session bound a new one (see below). `ReceiverModel` registers the Bonjour service again if the port changed. |

`bridge-engine`'s `UdpReceiver` gained `send_to_source` for the mic. The gate
itself (`bridge_proto::arbiter::SourceGate`) is unchanged.

### The phone handoff client

SuiteCore also carries the iPhone's side of the phone handoff
(`docs/phone-handoff.md`): `HandoffClient`, the `peer-link` client
(`crates/peer-link/src/net/client.rs`) that keeps the link to the paired
Mac, with its pairing keys in the keychain. Only
`Handoff/RustHandoffClient.swift` imports it, like the receiver.

- The browse for the Mac stays in Swift (`PeerBrowser`: `NWBrowser`, then
  `DNSServiceResolve` and `DNSServiceGetAddrInfo` for the addresses); the
  results go in as `HandoffFoundMac`s and come back as `HandoffPeer`s
  (`handoffPeers`). The service type `_audiosuite-peer._tcp` is listed
  under `NSBonjourServices`.
- The calls that send a request (`pair`, `list`, `release`, `report`,
  `takeBack`) block until it was written to the session: the model calls
  them off the main actor. Events arrive on the client's thread.
- Core Bluetooth (the one-time LE link) and the audio session (the route
  watch) are Swift's: `CoreBluetoothHeadphoneLink` and
  `AudioSessionRouteWatcher`, behind protocols so `HandoffModel` and
  `MoveCoordinator` are tested with fakes in `ReceiverTests`
  (`HandoffTests.swift`).
- The app links the `keychain` feature of `peer-link`; on targets without
  a keychain the client reports `Unsupported`.

### A dead socket is rebound

iOS can reclaim the sockets of a suspended app, for example after the receiver
yielded the audio to another app and the screen locked. The Swift `UDPReceiver`
recreated a failed `NWListener` on the same port. The Rust session does the same:

- A receive thread counts hard errors in a row, with no datagram and no timeout
  between them. It backs off from 1 ms to 100 ms between them. After 12 of them
  (about half a second) it treats the socket as dead and ends. A transient error,
  such as the ICMP "port unreachable" that Windows reports after a sender
  vanished, is followed by a timeout or a datagram and does not count.
- The session's event thread then closes the sockets and binds new ones
  (`UdpReceiver::rebind`). It uses the same port when that port is free, and any
  free port otherwise. The gate, the known senders (so the mic replies) and the
  counters carry over. The session reports `SocketRebound { port }`.
- If the bind fails, the session reports `Error` and tries again every second.

This is tested by injecting receive failures (`inject_receive_failure` in
`test-support`). Whether iOS lets the app bind the port again after it reclaimed
the socket can only be checked on a device (live test step 5).

## Building

SuiteCore's XCFramework and generated Swift are not committed. Build them before
building the Receiver:

1. From the repository root (needs Xcode, Rust and the targets
   `aarch64-apple-ios` / `aarch64-apple-ios-sim`):

   ```bash
   scripts/build-suitecore.sh
   ```

   It installs `apple/SuiteCore/Artifacts/app/SuiteFFI.xcframework` and
   `Sources/SuiteCore/Generated/app/suite_ffi.swift`. Both are gitignored and must
   come from the same build. Rebuild after pulling Rust changes.
2. In `apple/mac-audio-bridge`:

   ```bash
   xcodegen generate
   xcodebuild -project MacAudioBridge.xcodeproj -scheme Receiver \
     -destination 'generic/platform=iOS' build
   ```

   The scheme's tests (`ReceiverTests`, hostless: no app launch, no audio output)
   send BridgeCore-encoded datagrams over loopback to the engine and call its render
   block into plain buffers:

   ```bash
   xcodebuild test -project MacAudioBridge.xcodeproj -scheme Receiver \
     -destination "id=$(../../scripts/pick-ios-simulator.sh)" CODE_SIGNING_ALLOWED=NO
   ```

`project.yml` always references the SuiteCore package, so Xcode resolves it for
every scheme. The Driver and MediaRemoteAdapter schemes are in the same project
and do not need SuiteCore. Their scripts (`install-driver.sh`, the repo's
`scripts/release-macos-tray.sh`) and CI's macOS build step run `xcodebuild`
with `SUITECORE_VARIANT=none`. With that value, `apple/SuiteCore/Package.swift` vends a stand-in `SuiteCore` target whose
only source is an `#error`, so resolution needs no XCFramework. Build the Driver
or the adapter by hand the same way, or build SuiteCore first. The choice is an
environment variable, not a check for the built files, because SwiftPM caches
the evaluated manifest by its environment, not by other files.

The XCFramework has arm64 device and Apple-silicon simulator slices only, so the
Receiver excludes `x86_64` for the simulator.

## Known differences from the removed Swift engine

- **The render thread never waits on a lock** (the Swift engine took an
  `os_unfair_lock`). SuiteCore's jitter buffer is guarded by a
  `std::sync::Mutex` that the UDP thread's `insert` and the stats calls take;
  the render callback only tries it (up to 256 times, under 10 µs, no syscall).
  If it stays taken, the callback conceals that 5 ms slot instead of waiting
  and counts it in `contendedPops`. The late frame is dropped at the next pop
  when the buffer is above its target (`caughtUpPops`), so a missed slot adds
  no lasting latency (a 20 ms Opus frame keeps its first slot; a later part
  goes instead). One stats snapshot per UI tick keeps the
  stats side of that small (`withStatsSnapshot`).
- **Voice service class.** The receive socket carries what the Swift
  listener's `.interactiveVoice` set: DSCP EF and `NET_SERVICE_TYPE_VO`
  (`bridge_engine::voice_socket`), also after a rebind, so the keepalives and
  the phone mic leave with it too.
- **Stats log keys.** `stats.jsonl` lines are the session's (desktop receiver
  keys plus `"engine": "rust"`, the render timing `maxRenderMs`,
  `maxCallbackGapMs`, `contendedRenders`, `contendedPops`, `caughtUpPops`) with the app's fields (route,
  interruptions, restarts, source, path, data use) merged in.
