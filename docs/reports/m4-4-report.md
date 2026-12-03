# M4.4 report: the Rust engine is the iOS receiver's only engine

Branch `m4-4-rust-default`, on main after PR #20 (M4.3: the Rust engine
behind a debug flag) and #24 (the tray takes over the driver).

## What changed

- **Rust is the only playback engine.** The receiver always plays through
  `RustPlaybackEngine` (SuiteCore). Removed from the app:
  - `SwiftPlaybackEngine`, its render context and the `PlaybackEngineKind` switch;
  - `UDPReceiver.swift`;
  - Settings → Developer → "Rust playback engine" and the
    `debugRustPlaybackEngine` key;
  - the Swift `StatsLine` log path;
  - the opt-in `ReceiverRust` target, the `Receiver-Rust` scheme,
    `config/xcodegen-suitecore.yml` and `scripts/generate-rust-receiver.sh`.

  The `Receiver` target links SuiteCore, and its scheme runs the hostless engine
  tests (`ReceiverTests`, formerly `ReceiverRustTests`). BridgeCore is unchanged:
  the Mac sender and the compatibility checks still use its jitter buffer and
  playout reader.
- **No more "first Mac kept for good".** suite-ffi lets the app drive the gate:
  - `Receiver::set_gate_mode(GateMode)` sets which Macs pass;
  - the event `ReceiverEvent::SourceAdopted { tag }` reports a stream the open
    gate adopted by itself;
  - `set_expensive_path`, `send_mic`, `stream_profile` and
    `seconds_since_last_audio` complete what `SourcesModel` and `MicrophoneModel`
    used from `UDPReceiver`.

  `SourcesModel`'s arbiter now sets the Rust gate exactly as it set the Swift one.
  `bridge-engine`'s `UdpReceiver::send_to_source` sends on a sender's flow.
- **Phone microphone kept.** "Talk through iPhone" works again with the Rust
  engine (#20 hid it). `MicSender` still encodes the datagrams in Swift, so the
  wire format (`MABA` version 5) is unchanged. They now leave from the Rust
  session's socket, on the flow of the Mac that asked, like the keepalives.
- **Failed start is not a crash.** The session starts in `ReceiverModel.start()`.
  A failure shows as the model's failed phase, and until the start the engine
  renders silence.
- **#19 on the Rust path:** yielding to other apps, the Resume control, and the
  Mac pause on yield / play on resume. These live in `PlaybackController` /
  `SourcesModel`, shared by the engine. On resume, `restart()` drops the audio
  that arrived while yielded, and the watchdog is reset. Both are tested on the
  Rust engine (below).
- **The render callback never waits on a lock.** The Rust engine read the
  jitter buffer under a `std::sync::Mutex` (a pthread mutex on Apple) that the
  UDP thread's `insert` and the stats calls also take. Now:
  - `JitterBuffer::try_pop_into` only tries the lock; `bridge_engine::try_jitter_source`
    retries it 256 times with a spin hint (under 10 µs, no syscall), then gives
    up: the reader conceals that one 5 ms slot and `PlayoutShared::contended_pops`
    counts it (stats `contendedPops`). The missed slot's frame is dropped at
    the next pop when the buffer is above its target (`caughtUpPops`), so it
    adds no lasting latency. The first slot of a 20 ms Opus frame is never
    dropped (the reader decodes the frame from it); a later part goes instead.
    Nothing allocates on that path either.
  - Debug builds check it: the render callback runs in a
    `bridge_core::realtime::RealtimeScope`, and the jitter buffer's and the
    session's blocking lock helpers assert they are not called inside one.
  - The desktop receiver keeps the waiting `jitter_source`.
  - The UDP receive and keepalive threads run at the user-interactive QoS
    class, as the Swift receiver's queue did.
- **Voice service class on the socket again.** The Swift listener used
  `.interactiveVoice`; the Rust socket had nothing. `bridge_engine::voice_socket`
  marks the receive sockets (first bind, ephemeral fallback, rebind) as the
  sender's: DSCP EF in the TOS byte / IPv6 traffic class, and on Apple
  `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO`. The keepalives and the phone mic
  leave from those sockets. On Apple the IPv6 traffic class is now set with
  `setsockopt` (socket2 has no setter on iOS), so the sender's IPv6 socket on
  iOS gets it too.
- **Build:** without a built XCFramework, `SUITECORE_VARIANT=none` resolves a
  stand-in SuiteCore package. The Sender / Driver scripts, the tray release
  script (`scripts/release-macos-tray.sh`) and CI's macOS build step set it. CI's
  `apple-bridge` job builds SuiteCore's app variant, then builds and tests the
  Receiver on a Simulator. `scripts/pick-ios-simulator.sh` was split out of
  `test-ios.sh` for that. Details: `apple/mac-audio-bridge/docs/rust-engine.md`.

## Tests added

- Rust (`cargo test`):
  - `suite-ffi/tests/session.rs::the_gate_follows_the_app_and_reopens`: adoption
    event; switching to a second Mac while the first streams; mic replies on the
    right flow only; reopening the gate re-adopts; expensive-path keepalive flag;
    no mic after stop.
  - `bridge-engine/tests/udp_receiver.rs::replies_go_back_on_the_flow_of_the_source_tag`.
  - Render path: `suite-ffi` `a_held_jitter_lock_conceals_instead_of_waiting_and_adds_no_latency`,
    `opus_20_ms_frames_recover_from_a_locked_slot_in_any_part`,
    `render_never_waits_while_other_threads_hammer_the_buffer`,
    `the_render_path_takes_no_blocking_lock`; the allocation test now also
    renders callbacks that find the buffer locked; `bridge-core`
    `try_pop_*` and `realtime` tests.
  - Voice class: `bridge-engine` `voice_socket` tests,
    `both_receive_sockets_carry_the_voice_service_class`, and read-backs after
    a rebind and on the mic reply socket.
- Swift (`ReceiverTests`, iOS Simulator, hostless, no audio):
  - `followsTheArbiterFromMacToMac`: BridgeCore's `SourceArbiter` drives the
    engine's gate, as `SourcesModel` does. Mac A is adopted, the user picks Mac B
    while A streams, the user disconnects B and Mac C is adopted, then back to
    Mac A. The mic goes to the active Mac's flow only. It replaces
    `keepsTheFirstSenderAndDropsAnother`.
  - `resumeAfterYieldPlaysFreshAudioWithoutAStall` (#19): datagrams keep arriving
    while rendering is stopped. After `restart()` the backlog is never played,
    fresh audio plays, and a reset watchdog sees no stall.
  - `anUnstartedEngineRendersSilenceAndReadsZero`: the inert engine before the
    start; settings made before the start apply.
- Mutation checks:
  - a no-op `setGateMode` fails `followsTheArbiterFromMacToMac`;
  - a `restart()` that does not reach the renderer fails
    `resumeAfterYieldPlaysFreshAudioWithoutAStall`.

## Gates

See the PR description for the counts of the pushed commit.

## Open

- Live tests on iPhones and two Macs (steps in the PR).
- Differences from the removed Swift engine are listed in `rust-engine.md`.
- A dead UDP socket is rebound on the same port, as the Swift listener was
  recreated. Whether iOS lets the app take the port back after it reclaimed
  the socket is still to be confirmed on a device (live test step 5).
