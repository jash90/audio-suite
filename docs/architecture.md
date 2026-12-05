# Architecture

Goal: one Rust code base that covers two macOS tools and two new feature groups (MAB, BTI, PAA, PH;
see [feature-matrix.md](feature-matrix.md)) and runs on macOS, Windows, Linux,
iOS and Android. It stays wire-compatible with today's Swift BridgeCore
([protocol.md](protocol.md)).

Confidence tags: **[Certain]** checked here (code read or run, or docs looked
up today), **[Likely]** from experience and not verified during analysis,
**[Guessing]** an estimate.

## 1. The core/platform boundary

The rule: **anything that touches an OS API is platform code. Everything else
is core and must build for all five targets with `cargo check` and no C
toolchain.** `bridge-opus` is the single exception, because it carries C.

Core crates must be:

- **Deterministic:** no clock reads (time is passed in as `arrival_time: f64`
  or an injected clock), no randomness, no I/O.
- **Realtime-safe on the audio path:** no allocation, no locks held across a
  callback, and no syscalls in `pop_into`, `PcmFrameReader::read`,
  `LinearResampler::process` or `SpscConsumer::read`. The jitter buffer
  keeps Swift's two short mutexes (playout state and estimator), which
  matches today's behaviour; the render callback only ever takes the
  playout-state one, inside `pop_into`, never across the Opus decode.
  [Certain]
- **Golden-tested against Swift** wherever Swift has the same logic
  (`scripts/compat-check.sh`).

The realtime boundary sits between the network thread and the audio callback.
Since the M2 closeout the receiver plays like the iOS app: the device
callback pulls the playout reader itself, with no ring or pump thread in
between (`bridge-engine::pipeline::PlayoutRenderer`, an
`audio_io::RenderSource`):

```
UDP socket thread                    audio device callback (OS realtime thread)
  datagram → AudioDatagram::decode     PlayoutRenderer::render
  → JitterBuffer::insert ──[lock]──►     → JitterBuffer::pop_into  (short lock, slot copy)
                                         → PcmFrameReader: Opus decode / PLC / fades
                                         → LinearResampler (only if device ≠ 48 kHz)
                                         → gain → render_stereo ─► device buffer
```

What the listener waits for is therefore the jitter-buffer depth plus the
device's own latency (buffer + device latency + safety offset), the same two
terms as on iOS; the resampler carries at most a couple of frames when
upsampling. `SpscConsumer` still implements `RenderSource`, and
`AudioSource` keeps the ring for the M3 capture path (device callback →
ring → encoder thread).

## 2. Crates

| Crate | State | Contents | Platform deps |
|---|---|---|---|
| `bridge-core` | **done** | AudioFormat, AudioPacket/AudioDatagram v6, RedundancyPacker, DelayHistogram, JitterBuffer, SPSC ring | none |
| `bridge-opus` | **done** | vendored libopus 1.5.2 built by `cc`, handwritten FFI, safe Encoder/Decoder | C compiler for target |
| `bridge-proto` | **done (M1)** | ControlProtocol v5 (envelopes, Swift-exact JSON, framing decoder, fuzzed), media control and NowPlaying, MicDatagram v5 + packer + frame reader, keepalive, trust rule, quality ladders and data rate, receiver selection/liveness, source arbiter, path failover, Tailscale status parser | `serde`, `serde_json`, `unicode-segmentation` |
| `bridge-engine` | **receiver done (M2), macOS sender (M3.1)** | receiver: UDP ingest + keepalives, control client, playout renderer pulled in the device callback (reader → resampler → gain), sink supervisor (watchdog, device errors, default-output changes), stats JSONL. Sender (M3.1, see below): frame encoder and framing loop golden-tested against the Swift Mac sender, sender core (source → resampler → 5 ms frames → packer), own clock for a starved source, control listener + control state machine (port of the Mac sender's remote logic), UDP socket with keepalive liveness, service threads and stats JSONL. M3.5/3.6: takeover between senders (`claim`, release by name, see [reports/m3-5-6-report.md](reports/m3-5-6-report.md)), Internet mode (tailnet book, local ↔ tailnet path failover, WAN profile and Internet quality, Tailscale status behind a probe trait). Later: mic return | `socket2` |
| `audio-io` | **cpal sink done (M2), cpal capture (M3.1)** | traits `AudioSink` (pulls a `RenderSource` in the callback), `AudioSource` (fills an SPSC ring: cpal input devices, or an output device captured as a loopback, on macOS 14.6+ a Core Audio process tap of that device), `SystemCapture`; cpal sink pinned to a device id (never cpal's self-rerouting default stream), 5 ms device buffer like iOS, never plays to Mac Audio Bridge's virtual devices; callback timing and output-latency counters; feature-gated backends: `macos-tap` (objc2 + CATapDescription), `wasapi-loopback` / `wasapi-process-loopback` (`windows` crate), `pipewire` (`pipewire-rs`), `aaudio` (through cpal/oboe) | per backend |
| `discovery` | **mdns-sd done (M2)** | trait `Discovery`; `mdns-sd` backend (desktop, Android with multicast lock); on Apple, advertising goes through the system daemon (`dns_sd`), which reports the registered name (renamed on a conflict); in the apps a **foreign trait implemented in Swift** with Network.framework | `mdns-sd` |
| `bt-idle` | **done (M6, live test pending)** | BTI idle-disconnect (macOS input: CoreAudio `DeviceIsRunningSomewhere` listeners on Bluetooth outputs, `suite bt-idle`; the loop is `bt_idle::host`, shared with the tray app's Settings toggle "Disconnect idle Bluetooth headphones"): `IdleController` (idle timer, grace window, snooze, cooldown, sleep, per-device exceptions) on an injected `audio_io::Clock`, `PlaybackDetector` (confirm window), `SilenceCounter`, settings (Swift-compatible JSON); backends behind `BtBackend`: IOBluetooth `closeConnection` (objc2, macOS), BlueZ `Device1.Disconnect` (`zbus`, Linux; logic tested with a fake), Windows notification-only | `objc2` (macOS), `zbus` (Linux) |
| `bt-control` | | BTI state machine (pure, injected clock) + backends: IOBluetooth (objc2), BlueZ (`zbus`), Windows best-effort | per backend |
| `dsp` | **M7a done** | done: RBJ-cookbook biquads (peaking, low/high shelf, low/high pass), cascaded EQ (16 slots, smoothed updates; a 10-band EQ is `with_peaking_bands` + ISO 266 octave centres), smoothed gain stage, stereo-linked lookahead peak limiter; f32 interleaved stereo, no allocation in `process` ([clean-room.md](clean-room.md), [m7a-report.md](reports/m7a-report.md)). Planned: AutoEQ preset import, loudness compensation, leveler (clean-room, M7) | none |
| `peer-link` | **M8.2: core, node and tray tab done (macOS adapters compiled, not live-tested); protocol version 2 (phone handoff) with its Mac side (T3A) and the iPhone client half (T3B) done, the live test is open** | peer handoff (clean-room, [m8-spec.md](m8-spec.md)): own protocol on `bridge-proto` framing, pairing with a one-time code (SPAKE2 + HKDF + key confirmation), ChaCha20-Poly1305 sessions with per-direction keys and sequence numbers, handoff state machine (release → acknowledgement → take over, timeouts, rollback) on a virtual clock; sessions that reconnect (`supervisor`: who dials, backoff, ping/dead link, crossing-session rule); feature `net`: blocking TCP shell (`Link`, `Runner`, CLI flows, long-lived `Node` with one session per peer and a process-wide device claim table); traits `KeyStore`, `DeviceControl`; adapters behind features: `keychain` (the Apple keychain through `security-framework`, macOS and iOS), `macos` (that and IOBluetooth through `objc2-io-bluetooth`); discovery `_audiosuite-peer._tcp` through `discovery` (the iPhone app browses with `NWBrowser`); protocol version 2: the phone handoff, the Mac side (`net::Node`, `net::Runner`) and the phone's `net::Client` (the other end of a session, kept up the same way), both with tests ([phone-handoff.md](phone-handoff.md); T3A and T3B, the live test is open) | `spake2`, `hkdf`, `hmac`, `sha2`, `chacha20poly1305`; macOS: `security-framework`, `objc2-io-bluetooth` |
| `suite-ffi` | **receiver facade done (M4.1)** | UniFFI 0.33 (proc macros) for Swift and Kotlin: `Receiver` session (UDP ingest, jitter buffer, one control client, watchdog, events to a foreign `ReceiverListener`), control actions, stats snapshot and JSON stats line; `Renderer` pulled by the app's audio callback through the C function `suite_ffi_render` (no allocation, no locks beyond the jitter buffer's); discovery and the audio session stay native (see [reports/m4-1-report.md](reports/m4-1-report.md)); T3B adds `HandoffClient`, the phone handoff's `peer-link` client with its events to a foreign `HandoffListener` (pair with the code, list the Mac's devices, release, report, take back) | `uniffi`, `peer-link` |
| `apps/desktop`, `apps/desktop-core` | **macOS v1 built (M5)** | Tauri 2 tray app, now for macOS too (Windows and Linux paused): menu-bar icon (`LSUIElement`), popover window with a static HTML/JS UI, sender and receiver controls, settings, launch at login (autostart plugin, off by default). `desktop-core` holds the state, settings, commands and the engine facade without Tauri (see [reports/m5-macos-report.md](reports/m5-macos-report.md)); M8.2 adds the "Devices" tab (`desktop-core::peers`, `peer-link` node; see [reports/m8-2-report.md](reports/m8-2-report.md)) | `tauri`, `tauri-plugin-autostart` |
| `apps/desktop-gpui` | **macOS native window, stage 1 (M5)** | The menu-bar app's window in native Rust (GPUI with gpui-component) next to the Tauri app: three layers (GPUI-free core with the command registry and view models; shared UI services such as the ⌘K palette, keys, theme tokens, tray; swappable looks: the P3 command centre and a plain list). Send area complete; the other areas follow. Needs Rust 1.100 (see [msrv.md](msrv.md) and [reports/m5-gpui-report.md](reports/m5-gpui-report.md)) | `gpui-kit` (`gpui-pre`, `gpui-component`), `tray-icon` |
| `apps/apple`, `apps/android` | | native UIs (SwiftUI, Compose) over `suite-ffi` | Xcode, Gradle |

The macOS AudioServerPlugIn driver **stays as it is**: C in coreaudiod, out of
Rust, in `apple/mac-audio-bridge/Driver`. A Rust plug-in would gain nothing, and
the driver must stay tiny and stable. [Likely]

### The sender (M3.1)

```
capture (cpal callback) ─► SPSC ring ─► pipeline thread, 2.5 ms tick
  │ input device, or loopback of           SenderCore: resample to 48 kHz,
  │ an output device (macOS process tap)   gain, 5 ms frames, Opus/PCM,
ToneSource (free-running, no device)       RedundancyPacker ─► UdpSender
                                                               (DSCP EF, voice class)
control thread: ControlServer (TCP 49001 or any) ─► SenderController ◄─ browse
  _macaudiobridge._udp; liveness from MABK keepalives every 500 ms; 1 Hz status
  heartbeat, data usage, sender-stats.jsonl
```

A live device paces the stream itself: the core encodes what the device
delivered, as the Swift `FrameConverter` does. The sender clock fills in
only for a free-running source (the tone) and for a device that stops
delivering for 60 ms (a loopback with nothing playing, a device that
stalls): zero frames on the 5 ms grid, sequence and sample time continuous,
no discontinuity flag. When it falls more than 200 frames behind (a
suspended process) it re-anchors instead of sending a burst.

## 3. UI and bindings: options compared

| | A: Tauri 2 everywhere | B: native UI everywhere + UniFFI | **C: hybrid (chosen)** |
|---|---|---|---|
| UI tech | Web UI in system webview, Rust backend | SwiftUI (macOS, iOS), Compose (Android), WinUI/C# (Windows), GTK4 (Linux) | SwiftUI + Compose over UniFFI on Apple/Android; Tauri 2 on Windows + Linux |
| Mobile OS integration | Must be written as Tauri **mobile plugins in Swift/Kotlin** anyway (`Plugin` subclass, `@objc func cmd(_ invoke: Invoke)` / `@TauriPlugin` + `@Command`) [Certain, Tauri v2 docs] | Direct | Direct |
| Reuse of today's apps | Throws away the shipped SwiftUI iOS and macOS apps | Keeps them | Keeps them; Swift BridgeCore is replaced by Rust step by step behind the same UI |
| Calls from Rust to Swift/Kotlin (audio-session events, discovery) | Plugin events/commands (stringly JSON) | UniFFI foreign traits (`#[uniffi::export(with_foreign)]`, implemented as Swift/Kotlin classes) [Certain, UniFFI docs] | as B |
| Number of UIs | 1 | 5 | 3 (Apple shared SwiftUI, Android, one Tauri) |
| Menu-bar / tray utility feel | OK on desktop, webview memory cost [Likely] | Best | Best on Mac; OK on Win/Linux |
| Risk | Background audio + mic in a webview app on iOS/Android is the least-trodden path [Likely] | Two extra native desktop UIs that nobody maintains today [Certain] | Two UI stacks (native + web) to keep consistent [Certain] |

**Decision: C.** Reasons, in order:

1. **The hard parts on mobile are lifecycle, not UI.**
   - On iOS that means AVAudioSession categories, `UIBackgroundModes audio`,
     the "mic cannot start in background" rule, and the local-network
     permission plus NWBrowser.
   - On Android it means foreground service types `mediaPlayback` and
     `microphone`.
   - With Tauri all of this is Swift/Kotlin plugin code anyway, so Tauri
     saves nothing on mobile and adds a webview to an audio app. [Certain
     for the plugin model, Likely for the cost]
2. **Incremental migration.** The iOS and macOS apps exist and work. Option C
   lets us replace `BridgeCore` (Swift) with `suite-ffi` (Rust) inside them,
   one module at a time (jitter buffer → receiver → sender), with the golden
   tests proving equality. No big-bang rewrite. [Certain]
3. **Windows and Linux have no app today.** One Tauri tray app covers both
   with one UI. Native WinUI + GTK would double that for no user-visible gain
   in a settings-and-tray utility. [Likely]

**Rejected alternative: A (Tauri 2 everywhere).** It is the simplest story on
paper, but it discards the working Apple apps and still requires Swift/Kotlin
plugins for every mobile capability that matters. B is also rejected,
because of cost on desktop.

**Update 2026-12-02: the desktop app also covers macOS.** The user decided
on "all apps in Rust where possible", so the Tauri 2 tray app
(`apps/desktop`) is now the macOS menu-bar app as well, on top of the Rust
sender and receiver (`bridge-engine`). The Swift Mac sender was the
reference until the Tauri app replaced it; it was retired on 2026-12-03 after
a parity check ([reports/m5-sender-parity.md](reports/m5-sender-parity.md)).
The virtual-device driver stays in C++ (see above); the tray app bundles it
and installs or updates it with the administrator prompt. iOS and Android keep native UIs over `suite-ffi`.

Revisit the decision if:

- the macOS app should become identical to Windows/Linux (then move macOS to
  Tauri too), or
- Android needs no UI beyond a notification (then a minimal Kotlin shell is
  enough). [Guessing]

## 4. Build strategy

| Target | Toolchain | Artefact | Status here |
|---|---|---|---|
| macOS arm64/x86_64 | Rust + Apple clang | static lib → XCFramework slice; `uniffi-bindgen` Swift | arm64 **built and tested** (`cargo test`: 301 pass; 207 after M1, 70 after M0). x86_64 not built [Certain] |
| iOS arm64 (+ sim) | Rust `aarch64-apple-ios`, `aarch64-apple-ios-sim`; **needs full Xcode** for the iphoneos SDK; `IPHONEOS_DEPLOYMENT_TARGET` must be set (18.0) so libopus and Rust agree | XCFramework | Xcode 27.2: whole receiver stack **builds**; `suite-ffi` static libraries for device and Apple-silicon simulator packed as `SuiteFFI.xcframework`, generated Swift bindings compiled and linked against both slices. **Not run**: no iOS Simulator runtime installed [Certain] |
| Android arm64 (+ armv7, x86_64) | Rust + NDK r27 clang (`cargo-ndk` later) | `.so` per ABI + UniFFI Kotlin | `bridge-core` check passes. Whole workspace **compiles and links** for `aarch64-linux-android` (test binaries are ARM64 ELF). **Not executed** (no device run) [Certain] |
| Windows x64/arm64 | MSVC; `cc` builds libopus with cl.exe | Tauri bundle (MSI/NSIS) | `bridge-core` check passes. `bridge-opus` **not checked** (needs MSVC or cross toolchain) [Certain] |
| Linux x64/arm64 | gcc/clang, PipeWire dev headers (later) | Tauri AppImage/deb, Flatpak later | `bridge-core` check passes. `bridge-opus` **not checked** (needs a Linux C cross toolchain) [Certain] |

Scripts:

- `scripts/check-targets.sh`: all cross checks. It finds the NDK and skips
  iOS C builds when no SDK is present.
- `scripts/compat-check.sh`: regenerates the Swift fixture and runs both
  compatibility directions.

CI plan [Likely]: one macOS runner (Apple slices, Android via NDK, the Swift
golden), one Linux, one Windows. The Opus bit-exact check runs on arm64
macOS only. Everywhere else it uses the tolerance path (see
`crates/bridge-opus/tests/opus.rs`). The declared `rust-version` floors are
checked with exactly those toolchains (`scripts/check-msrv.sh`, see
[msrv.md](msrv.md)).

libopus decision:

- **What we use:** our own `bridge-opus` crate. It builds the same vendored
  libopus 1.5.2 sources as the Swift package, with the same defines
  (`OPUS_BUILD USE_ALLOCA HAVE_LRINT(F)`, `-O2`, float path, no dnn/), through
  the `cc` crate, with 9 handwritten FFI function declarations. It is one
  tree: `apple/mac-audio-bridge/ThirdParty/opus/Sources/COpus` is a symlink
  to `third_party/opus`.
  - Rust and Swift run the same codec version and flags, which made the
    output bit-identical on this Mac [Certain].
  - No cmake, no libclang, no system libopus.
  - C varargs `opus_*_ctl` can be called directly from Rust.
- **Rejected: `audiopus` / `opus` crates.** `audiopus_sys` 0.2.2 (the
  latest) builds its bundled libopus with `cmake::build` (`build.rs` line 50).
  That bundled libopus predates 1.5: its headers have no DRED/OSCE controls.
  [Certain, crate source read today] A different libopus version would break
  the bit-exact guarantee, and cmake becomes a build dependency on every
  host.
- **Rejected: bindgen.** It needs libclang on every build host for an API
  of nine functions.
- This is a third route beside the two options considered in the M2 plan ("existing crate or
  bindgen"): `cc` + handwritten FFI.

## 5. Milestones (order and why)

| # | Milestone | Done when | Why this order |
|---|---|---|---|
| M0 | **Core + Opus + Swift compatibility** (done) | `cargo test` green, `compat-check.sh` green | foundation, proves wire compatibility |
| M1 | `bridge-proto` (**done**) | control envelopes, framing, mic datagram, keepalive golden-tested against Swift (extend `tools/swift-golden`) | everything that talks to the existing apps needs it |
| M2 | Desktop **receiver** CLI (**macOS receiver done; 30-min Wi-Fi gate open**: playout in the device callback like iOS, see [reports/m2-report.md](reports/m2-report.md); Linux run 30 min in a PipeWire container without realtime scheduling, Windows compiled, not run) (`cpal` output) on macOS/Windows/Linux | plays a stream from today's Mac sender, Bonjour + control session with the Mac; 30 min on Wi-Fi without device gaps, latency not above iOS in the same `JitterLatencyMode` | first cross-platform user value, at zero risk to the existing apps |
| M3 | Desktop **sender** (**3.1 macOS sender and 3.4 control server built; iPhone live test open**, see [reports/m3-1-report.md](reports/m3-1-report.md); 3.2 Windows WASAPI loopback and 3.3 Linux PipeWire monitor paused) | today's iPhone app plays Windows/Linux audio unchanged | the main new capability: MAB beyond the Mac |
| M4 | `suite-ffi` + iOS app uses the Rust receiver behind a flag; Android receiver app | A/B listening tests equal; golden tests pass inside the app | migration with a rollback switch |
| M5 | Tauri 2 tray app (**macOS v1 built, live test open**, see [reports/m5-macos-report.md](reports/m5-macos-report.md); Windows/Linux paused) | device list, connect, quality, volume | UI only after the engine works |
| M6 | BT idle disconnect | Linux (BlueZ) full, macOS full, Windows best-effort | small, independent, easy to test with an injected clock |
| M7 | DSP + per-app audio (PAA, clean-room) | Linux PipeWire first, then Windows process loopback (20348+), then macOS tap | DSP is pure; per-app needs the most platform work |
| M8 | Peer handoff (PH, clean-room; **macOS first**, Windows/Linux paused; M8.1 protocol + adapters + CLI, M8.2 reconnecting node + tray "Devices" tab done, live test open, see [reports/m8-1-report.md](reports/m8-1-report.md) and [reports/m8-2-report.md](reports/m8-2-report.md)) | Mac ↔ Mac handoff of Bluetooth headphones and an Apple HID peripheral (Magic Keyboard/Trackpad/Mouse) with `suite peer handoff`, rollback on failure | depends on the `peer-link` protocol + per-OS BT pairing |
| M9 | Virtual devices off-Mac | Linux PipeWire virtual sink/source; Windows: decide on a signed driver (EV cert + attestation/WHCP) or stay with loopback | most expensive, least certain; last |

## 6. Known risks

- **Windows virtual device** needs a signed kernel driver. Without it,
  Windows can send only "what plays on the default device" (loopback), not a
  selectable "Phone" output. [Certain, MS signing docs]
- **macOS private APIs** (MediaRemote in MAB; monitor DDC on Apple Silicon
  and releasing a paired peripheral for PAA/PH) can break with any macOS
  update. The Rust port inherits the same risk. [Certain]
- **Toolchain on this Mac:** full Xcode is needed for iOS C builds and
  XCFrameworks. [Certain]
- **Loss-horizon coverage:** the 25 bridge-core Swift unit tests ported in M0 do not exercise
  the jitter buffer's loss-horizon boundary. Only the added golden trace
  `lossy-no-redundancy` does (a mutation there was caught after adding it).
  [Certain]
