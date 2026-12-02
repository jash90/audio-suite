# M4.1 report: suite-ffi

> The Swift mac-audio-bridge code now lives in this repository under `apple/mac-audio-bridge`. mac-audio-bridge SHAs below refer to the standalone repository (mapping in [protocol.md](../protocol.md)).

Branch `m4-suite-ffi` from main 3d67947 (local, not pushed).

## Gates (clean tree, report commit)
- `cargo test --workspace`: 330 passed, 0 failed (313 on main). New in `suite-ffi`: 13 unit, 1 realtime-safety, 3 session tests.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/check-targets.sh`: OK, and the iOS steps no longer skip (Xcode 27.2 is installed):
  - `bridge-opus` builds for `aarch64-apple-ios`;
  - `suite-ffi` builds for `aarch64-apple-ios` and `aarch64-apple-ios-sim`;
  - `suite-ffi` also links for Android as part of the existing workspace line.
- `crates/suite-ffi/scripts/test-bindings.sh`: Swift and Kotlin host tests pass.
- `crates/suite-ffi/scripts/build-xcframework.sh`: `SuiteFFI.xcframework` built (ios-arm64, ios-arm64-simulator). The generated Swift compiles and links against both slices.

Tool versions:

| | |
|---|---|
| Rust | 1.96 |
| UniFFI | 0.33.0, pinned exactly in `[workspace.dependencies]` |
| Swift | 6.4.2 (Xcode 27.2), bindings compiled in Swift 6 mode |
| Kotlin | kotlinc 2.4.0 (Android Studio's bundled copy) |
| JNA | 5.17.0 (from the Gradle distribution) |
| JDK | Zulu 17 |

**Toolchain floor:** `suite-ffi` sets `rust-version = "1.86"` (the workspace says 1.80). UniFFI 0.33's proc macros pull `cargo_metadata` 0.23 (Rust 1.86), and the `bindgen` feature pulls `askama` 0.16 (Rust 1.88). `cargo test --workspace` therefore needs Rust 1.86 or newer. CI uses `stable`, so it is not affected.

## Plan vs what was built
The plan's 4.1 row says "no audio types in FFI, only control", and its 4.3 row says Rust fills an SPSC ring that the render callback reads. Both predate the M2 closeout. M2 showed that a ring filled by another thread adds latency and underruns when the OS wakes that thread late. So the app's render callback pulls the Rust playout directly, as on the desktop and as `AudioOutput.swift` does today. Swift stays the owner of `AVAudioSession` and `AVAudioEngine`.

## API (proc macros, no UDL)
| Item | What it is | Why |
|---|---|---|
| `Receiver.start(config, listener)` | Binds UDP (49000, else any port), starts keepalives, an optional control client and an event thread | Covers the work of `UDPReceiver` + `JitterBuffer` + the control client in the iOS app |
| `ReceiverConfig` / `default_receiver_config(id, name)` | id, advertised name, network, latency, expensive path, port, IPv6, `SourceTarget`, `connect_on_status`, `watchdog` | The defaults are the iOS app's |
| `SourceTarget` | `None`, `Service {name, host, addresses, port}`, `Host {host, port}`; `set_source` swaps it at runtime | Discovery stays native. On iOS raw multicast needs Apple's multicast entitlement, so `NWBrowser` does it; on Android the plan picks `NsdManager`. The app passes the resolved Mac in. `None` keeps the app's own control clients. |
| `udp_port()` | The bound port | The app advertises it (see open items) |
| `stop()` | Sends `disconnect` if this session sent `connect`, closes everything, drops the listener, joins the event thread | Idempotent. Safe from inside the listener (no self-join). Dropping the listener breaks the Swift retain cycle. |
| `connect`, `disconnect`, `set_volume`, `set_muted`, `set_quality`, `set_internet_quality`, `media` | Control messages; `ReceiverError::NotConnected` / `UnsupportedByPeer` / `Stopped` | Volume is the Mac's virtual-device volume, as on iOS (`clients[id]?.send(.setVolume)`). There is no local gain in the API. |
| `set_latency_mode` | Like `ReceiverModel.setLatencyMode`: the live buffer is reconfigured for the current profile | |
| `update_hello(advertised_name, network, expensive_path, tailnet_addresses)` | Updates the keepalive's expensive-path flag and the hello, and resends the hello when connected | Like `SourcesModel.networkChanged` / `resendHello`, and a Bonjour rename. `ReceiverConfig.tailnet_addresses` sets the first hello. |
| `stats()` → `ReceiverStats` | What `ReceiverModel.refreshStats` and `logStats` read from the engine: jitter counters and delays, buffer/output/total latency, UDP counters, sender and its network kind, profile, codec, concealment, render calls and timing, control state | The 4.3 A/B compares these. The Mac-side fields (stream path, quality note, session bytes, MB/h, tailnet addresses, `usedBy`) are in `SourceInfo`. The app's own fields stay in Swift: route, interruptions, and the usage meter's byte totals per path. |
| `stats_json_line()` | The desktop JSONL line (Swift `StatsLine` keys plus the playout readouts, `engine: "rust"`) | Takes the per-line maxima, so call it at 1 Hz. The app merges its own fields (route, interruptions). |
| `ReceiverListener.on_event(ReceiverEvent)` | `ControlConnected`, `ControlDisconnected`, `SourceStatus`, `Claimed`, `Incompatible`, `Refused`, `SenderChanged`, `CodecChanged`, `AudioStalled`, `Error` | It is a foreign trait, not async, so Kotlin needs only JNA. It is called on the session's event thread with no session lock held. |
| `Renderer` (from `receiver.renderer()`) | `render_handle()`, `restart()`, `begin_fade_out()`, `set_output_latency(io, out)`, `render_calls()`, `partially_played_frames()`, `sample_rate()` | It mirrors `RenderContext` in `AudioOutput.swift`: the 10 ms fade, and a restart that resets the jitter buffer, reader and fade |
| `suite_ffi_render(handle, left, right, frames)` (C, `include/suite_ffi_render.h`) | 48 kHz stereo `f32` into two channel buffers, or interleaved when `right` is NULL, any frame count | This is the realtime entry point (see below) |
| `receiver_service_name`, `engine_version` | Helpers | |

Feature `test-support` exports `start_test_tone(port, frames, opus_frames)` and `FakeMac` (a loopback control server), for the Rust and binding tests only.

### Why a C function next to UniFFI
- UniFFI has no buffer-pointer argument type, so a `Vec<f32>` would be serialized into a `RustBuffer` on every call.
- Each object method call in the generated Swift does three things:
  - clones the handle (one more FFI call);
  - checks a `RustCallStatus`;
  - runs `uniffiEnsureSuiteFfiInitialized()`. On the first call that validates checksums, which should not happen on the audio thread.
- `suite_ffi_render` avoids all of this. The UniFFI `Renderer` object keeps the memory alive and carries every non-realtime operation.

## Realtime safety
| Evidence | Result |
|---|---|
| `tests/render_no_alloc.rs`: a counting global allocator over `suite_ffi_render` | **0** allocations and frees in 767 callbacks |
| The same test: UniFFI scaffolding, handle clone + scalar method `render_calls`, called like the generated Swift calls it | **0** Rust allocations |
| Mutation check: a `vec![0u8; 1]` added to `Renderer::render` | The test fails |
| Swift host test, `malloc_logger` probe on the calling thread, 2000 calls each | C render **0**; UniFFI scalar method **0**; a UniFFI function returning a `String` **2000** |
| `restart_waits_for_a_running_callback`, `a_busy_renderer_writes_silence_instead_of_waiting` | Pass |

Conditions of the `render_no_alloc` run:
- An 8 s real Opus stream with deterministic 3 % loss and 0–12 ms jitter, switching to PCM16 after 5 s.
- A fade-out during the run.
- Callback sizes 64–2049 frames: one chunk and several chunks, deinterleaved and interleaved.

The Swift probe has two positive controls:
- An un-elidable `malloc`/`free`.
- The `String` row above, which shows that allocations made inside a binding call are seen.

An earlier version of the probe reported "not measurable": the Swift optimizer removed the control `malloc`/`free` pair. With the control moved into C, the counts above are measured.

Rules the render path keeps:
- **Locks:** the jitter buffer's short state lock inside `pop_into` is the only one, as in M2 and the Swift engine, and Opus decodes after it is released. It is taken once at construction, because macOS std mutexes allocate on first lock.
- **The renderer's own state:** guarded by an atomic try-flag, not a mutex. `restart()` on the control thread spins on it. The render thread tries it once; if it is taken, it writes silence and counts `contended_renders`. It never waits.
- **Construction:** the Opus decoder is built at construction. Null handles or buffers and zero frames return 0, and a null handle zeroes the buffers.
- **libopus:** it is C and invisible to the Rust allocator. It is built with `USE_ALLOCA`, so its scratch space is on the stack.
- **Panics:** a panic inside the render path aborts, which is Rust's behaviour for unwinding out of `extern "C"`. No panic path is known.

## Bugs the binding tests caught
- **Swift:** a `Renderer.handle()` method collided with the `handle` property the generator puts on every object. It is renamed `render_handle()`.
- **Kotlin:** an error variant field named `message` clashed with `Throwable.message`. It is renamed `Io { reason }`.

## Binding tests on the host
- **Swift** (`bindings-tests/swift/main.swift`): runs a session against `FakeMac`.
  - Control path: connect-on-status, status event, volume, quality and media reach the fake Mac.
  - Audio path: an audio thread calls the C render every 5 ms while the test tone plays. Checks the sender event, the Opus then PCM16 codec events, and that the output is audible.
  - Also checks the stats and JSON line, the malloc probe, `NotConnected` / `Stopped` as Swift errors, and `disconnect` on stop.
- **Kotlin** (`bindings-tests/kotlin/Main.kt`, JVM + JNA): the same control path, plus stats with nothing rendering, the watchdog's `AudioStalled`, and exceptions.
  - The render path is not tested through JNA: on Android the audio callback will run in Rust (4.4).
- `cargo test` does not depend on swiftc, kotlinc or JNA. The script prints SKIP when one is missing.

## iOS build status
- Without `IPHONEOS_DEPLOYMENT_TARGET`:
  - `cargo check -p suite-ffi --target aarch64-apple-ios` passes.
  - `cargo build` fails to link the cdylib with `Undefined symbols: ___chkstk_darwin`. `cc` compiles libopus for the SDK version (27.2), while rustc links for iOS 10.
  - With `IPHONEOS_DEPLOYMENT_TARGET=18.0` (the iOS app's minimum) both slices build. The scripts set it.
- The XCFramework uses the static library. The iOS cdylib that cargo also produces cannot be used as linker input: `ld` reports "mis-aligned LINKEDIT string pool". iOS does not need it; if it ever does, use a separate crate type.
- Not built: an `x86_64-apple-ios` (Intel simulator) slice.
- The test helpers (`test-support`) stay out of the app artifacts: the XCFramework's generated Swift has no `FakeMac` or `startTestTone`, and the iOS static library has no such symbols.
- **CI:** the `targets` job (macos-14) now runs the iOS steps of `check-targets.sh`. Two consequences:
  - The simulator step skips unless the job installs `aarch64-apple-ios-sim`.
  - The 18.0 deployment target needs an iOS 18 SDK (Xcode 16 or newer) on the runner.

## What needs Xcode or a simulator next (4.2 / 4.3)
- **4.2:**
  - `scripts/build-xcframework.sh` exists here, under the crate. Still missing: an SPM package `SuiteCore` around it, and `xcodebuild test` on a simulator.
  - The simulator test needs an iOS Simulator runtime (`xcodebuild -downloadPlatform iOS`, about 8 GB). It is not installed.
- **4.3:** `RustPlaybackEngine` behind a debug flag in mac-audio-bridge. Wiring:
  - The `AVAudioSourceNode` render block calls `suite_ffi_render(handle, buffers[0], buffers[1], frameCount)`.
  - `AudioOutput.start()` calls `renderer.restart()` before `engine.start()`.
  - `beginFadeOut()` maps to `renderer.beginFadeOut()`.
  - The stats loop passes `ioBufferDuration` / `outputLatency` to `setOutputLatency`.
  - `AudioStalled` triggers `PlaybackController.startEngine`. Alternatively, pass `watchdog: false` and keep the Swift watchdog fed with `renderCalls()`.

## Open items and deliberate omissions
- **Advertising a Rust-owned socket on iOS.** Today `NWListener` owns the UDP port, advertises it, and sets `serviceClass = .interactiveVoice`. With Rust owning the socket:
  - the app must register `_macaudiobridge._udp` on `udp_port()` (`DNSServiceRegister` or `NetService`);
  - the socket needs the voice traffic class (`SO_NET_SERVICE_TYPE`), which `bridge-engine::UdpReceiver` does not set.
  - The Local Network permission keys stay as today.
- **One Mac per session.** The iOS `SourcesModel` features are not in the FFI: several control clients, `SourceArbiter` gate modes, path failover to tailnet addresses, manual hosts, and the source-adopted callback. The UDP gate is `AdoptAny`. In 4.3 either the app keeps `SourcesModel` (`SourceTarget::None`), or these move behind the FFI later.
- **Not surfaced:** the mic stream (`micStart` / `micStop` / `micState`, M4.7) and Now Playing (artwork bytes). The control client receives both; the facade drops them.
- **No local playback gain** in the API, matching the iOS app.

## Commits
See `git log 3d67947..m4-suite-ffi`.
