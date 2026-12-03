# Rust playback engine (debug A/B)

The iOS receiver can play through the Rust engine of this repository
(`crates/suite-ffi`, wrapped as the SwiftPM package `apple/SuiteCore`) instead of
the Swift one. This is for A/B listening tests only: it exists in **Debug builds
of the `ReceiverRust` target**, is off by default, and release builds always
play through Swift.

## How it is wired

- `PlaybackEngine` (`Apps/Receiver-iOS/Audio/PlaybackEngine.swift`) is what
  `AudioOutput` plays: the `AVAudioSourceNode` render block plus restart, fade-out
  and the playout counters.
  - `SwiftPlaybackEngine`: `UDPReceiver` → `JitterBuffer` → `PCMFrameReader`.
  - `RustPlaybackEngine` (`RustPlaybackEngine.swift`): SuiteCore's `Receiver` owns the UDP
    socket, the jitter buffer and the decoder. The render block calls
    `suite_ffi_render` with the renderer's handle. No UniFFI call runs on the audio thread.
- Both engines share the rest:
  - the audio session and `AVAudioEngine` (`AudioOutput`);
  - interruption, route and media-services handling (`PlaybackController`);
  - the watchdog. The Rust session runs with `watchdog: false`, and the app's
    `PlaybackWatchdog` reads the Rust counters, so both arms restart under the same rules.
  - The control connections to the Macs (`SourcesModel`).
- With Rust on, the Swift `UDPReceiver` is not started. The app registers
  `_macaudiobridge._udp` on the Rust socket's port with `DNSServiceRegister`.
  The service has the same name and TXT record as the Swift listener.
- The engine is chosen once at launch from the UserDefaults key `debugRustPlaybackEngine`:
  - Settings → Developer → "Rust playback engine" (shown only in Debug `ReceiverRust` builds);
  - or the launch argument `-debugRustPlaybackEngine YES`.
  - Change it, then quit and reopen the app. If the Rust session fails to start, the app
    logs it and plays through Swift; Settings shows the engine in use.

## Why a separate target, opt-in at generation time

SwiftPM resolves packages for the whole project. If `project.yml` always referenced
SuiteCore, a checkout without the built XCFramework (it is gitignored) could
not resolve packages, and every scheme would break, including Sender and Driver.
A second scheme or build configuration in the same project would not avoid that.

So the default `xcodegen generate` produces the project with no SuiteCore reference
at all. Its `project.pbxproj` was checked to be identical with and without the
include line in `project.yml`.
`project.yml` includes `config/xcodegen-suitecore.yml` only when `MAB_SUITECORE=YES`
is set at generation time. That file adds:

- the local package `SuiteCore` at `../SuiteCore` (`apple/SuiteCore`);
- the target `ReceiverRust`:
  - same sources, bundle id and name as `Receiver`, so the Mac sees the same phone;
  - built with the Swift compilation condition `SUITECORE`;
  - arm64 simulator only, because the XCFramework has no x86_64 slice;
- the scheme `Receiver-Rust`.

The Rust code compiles only under `SUITECORE && DEBUG`, so a Release build of
`ReceiverRust` contains no Rust engine. The default `Receiver` scheme is unchanged.
No SuiteCore build output is committed.

## Building the Rust variant

1. From the repository root (needs Xcode, Rust and the targets
   `aarch64-apple-ios` / `aarch64-apple-ios-sim`), build SuiteCore's app variant:

   ```bash
   scripts/build-suitecore.sh
   ```

   It installs `apple/SuiteCore/Artifacts/app/SuiteFFI.xcframework` and
   `Sources/SuiteCore/Generated/app/suite_ffi.swift`. Both are gitignored and must
   come from the same build. Rebuild after pulling Rust changes.
2. In `apple/mac-audio-bridge`, generate the project with the Rust target:

   ```bash
   scripts/generate-rust-receiver.sh
   xcodebuild -project MacAudioBridge.xcodeproj -scheme Receiver-Rust \
     -destination 'generic/platform=iOS' build
   ```

   Or open the project and run the `Receiver-Rust` scheme on the phone (Debug).

   The scheme's tests (`ReceiverRustTests`, hostless: no app launch, no audio
   output) send BridgeCore-encoded datagrams over loopback to the engine and
   call its render block into plain buffers:

   ```bash
   xcodebuild test -project MacAudioBridge.xcodeproj -scheme Receiver-Rust \
     -destination 'platform=iOS Simulator,name=<an iPhone>' CODE_SIGNING_ALLOWED=NO
   ```
3. Plain `xcodegen generate` returns to the project without SuiteCore.

## A/B live test

Use the same Mac, source material, phone, headphones, room and latency mode
(Settings → Delay) for both runs. Only the engine changes.

1. Install the Debug `Receiver-Rust` build on the phone. Start one long piece of
   audio on the Mac, for example a playlist or a long video, sent to
   "iPhone (Mac Audio Bridge)".
2. **Swift run:** in Settings → Developer, turn "Rust playback engine" off. Quit and
   reopen the app and check "Playing through: Swift". Listen for 10 minutes and note
   every audible dropout, click or drift.
3. **Rust run:** turn the toggle on, then quit and reopen the app. Check
   "Playing through: Rust (SuiteCore)" and that the Mac reconnects; it follows the
   Bonjour port. Listen for 10 minutes the same way.
4. Optional: repeat both runs in the opposite order, to rule out the time of day and
   Wi-Fi conditions.
5. Compare:
   - **Live (Details tab):** buffer, output and total latency, lost %, underruns,
     rebuffers, concealed frames, jitter and the p95 delay.
   - **Log:** Settings → Share stats log (`stats.jsonl`, one line per second).
     - Rust lines carry `"engine": "rust"`; Swift lines have no `engine` key.
     - Over each 10-minute window, take the growth of the cumulative counters:
       `underruns`, `underrunFrames`, `rebuffers`, `lost`, `concealedFrames`,
       `engineRestarts`.
     - Take the median and p95 of `outputMs` and `depthFrames`. On Rust lines also
       take `totalLatencyMs`.
     - Keep `delayP95Ms`, `maxInterArrivalGapMs` and `route` next to the counters, to
       separate network trouble from engine trouble.
   - Rust lines also report the render callback timing: `maxRenderMs`,
     `maxCallbackGapMs` and `contendedRenders`.

Known differences while Rust plays. Account for them when you compare the runs:

- **The first Mac is kept for good.** The Rust session's gate locks onto the
  first stream (source tag) it hears and SuiteCore has no call to reopen it, so
  any other Mac is dropped (`foreignDropped`) until the app is reopened, even
  after the first one stops. The Swift engine's gate locks the
  same way, but `SourcesModel`'s arbiter re-sets it (the Mac the user picks,
  reopening when that Mac leaves); with Rust the arbiter's gate is bypassed.
  `RustPlaybackEngineTests.keepsTheFirstSenderAndDropsAnother` pins this.
- **No phone microphone.** "Talk through iPhone" is hidden (Now and Settings),
  never armed and not restored at launch; the stored choice is kept for the
  Swift engine.
- **No voice traffic class on the socket.** The Swift listener uses
  `.interactiveVoice`, which can tighten Wi-Fi delay. Rust's socket does not set it yet.
- **The render thread can wait on a lock.** SuiteCore's jitter buffer is
  read under a `std::sync::Mutex` (a pthread mutex on Apple) that the UDP
  thread and the stats calls also take; the Swift engine uses `os_unfair_lock`.
- **Expensive path is fixed at start.** Cellular / hotspot changes reach the Mac
  through `SourcesModel`'s hello, but not the Rust keepalive flag.
