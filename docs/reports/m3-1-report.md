# M3.1 report: macOS sender (steps 3.1 and 3.4)

Branch `m3-macos-sender` from main `3d67947`, code HEAD `acda71a`; later commits change only this report (local, not pushed).
Status: **built and tested locally; the 30-min iPhone live test is open** (procedure at the end).
Steps 3.2 (Windows WASAPI loopback) and 3.3 (Linux PipeWire monitor) are paused.

## Gates (on 0c6160d, code as of acda71a, clean tree, `CARGO_TARGET_DIR=~/Projects/audio-suite-wt/.target-m3`)
- `cargo test --workspace`: 340 passed, 0 failed (313 at the M2 report)
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/compat-check.sh`: OK. This includes the new sender golden step; the regenerated fixtures were byte-identical to the committed ones.
- `scripts/check-targets.sh`: OK. It skips cpal (ALSA) for Linux on this Mac. `bridge-opus` for `aarch64-apple-ios` built.

## What changed
- **Frame encoder and framing loop** (`bridge-engine::stream_encoder`, `sender_frames`): a port of the Swift
  `StreamFrameEncoder` and of the framing part of `FrameConverter` + `RedundancyPackerBox` (`setProfile` before
  every `pack`, a fresh packer and a discontinuity on every run start).
- **Sender core** (`sender_core`): the `SenderSource` trait, `RingSource` (the capture ring), `ToneSource`
  (440 Hz, 0.25), per-channel `LinearResampler` to 48 kHz, gain, 5 ms frames.
  Pacing: a live device paces the stream itself, as in Swift. The sender clock (`SourceClock`) fills in only for
  the free-running tone and for a device that has delivered nothing for 60 ms. It sends zero frames on the 5 ms
  grid, keeps the sequence and sample time continuous, and sets no discontinuity flag. After more than 200 frames of
  lag (a suspended process) it re-anchors instead of sending a burst.
- **Control** (`sender_control`, `control_server`): a pure port of `SenderController+Remote`.
  - Sessions: hello dedupe by phone id; status on change plus a 2 s heartbeat; volume rounded to 0.01;
    `setQuality` limited to the LAN choices.
  - Selection: connect, disconnect and release (a release hold that clears on connect); a stored receiver.
  - The listener is a dual-stack TCP socket on 49001, or any free port when 49001 is in use. Peers outside
    loopback/LAN/tailnet are refused, and keepalive is 2/1/3.
  - Not ported (TODOs): media keys (3.7), `micState` and the mic return (3.6), Internet quality (WAN path).
- **UDP sender** (`udp_sender`): one socket per family with DSCP EF and `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO`
  (value 4 from the SDK header; the Network.framework `.interactiveVoice` class).
  Keepalives and mic datagrams from the target count as liveness; `ReceiverLiveness` runs every 500 ms and
  re-resolves the target on `Reconnect`.
- **Service** (`sender_service`): a pipeline thread on a 2.5 ms absolute-deadline tick (user-interactive QoS on
  macOS) and a control thread (server events, browse, liveness, a 1 Hz pass, `sender-stats.jsonl`).
  The UDP target is the phone's control-session IP with the port of its browsed `_macaudiobridge._udp` service
  (49000 until it resolves).
- **Capture** (`audio-io::CpalSource`): cpal input devices, or an output device given by name, which is captured as
  a loopback (on macOS 14.6+ a Core Audio process tap of that device, see below). Mono is doubled; channels past
  the second are dropped.
- **Link-local IPv6 phones**: a phone's control session can arrive over `fe80::…%en0`. The audio target keeps
  that scope id: only IPv4-mapped addresses are rewritten, and the browsed port is combined with the session
  address without dropping the scope.
  Browsed link-local addresses carry no scope, so the fallback path skips them.
  Sends the socket refuses are counted and shown as `SEND ERRORS n` in the status line and as `sendErrors` in
  the stats.
  A test runs a whole session over `fe80::1%lo0`; with the scope dropped, it fails (no audio arrives).
- **Discovery**: on Apple, advertising waits up to 2 s for the daemon's reply and reports the registered name, so a
  conflict rename ("MacBook Pro (4)") reaches `status.name`.
  The first version of this change dropped the registration right after creating it. The local check found the
  bug; it is fixed in d0972b3.
- **CLI**: `suite send [--device D | --tone] [--quality opus192|opus128|opus96|pcm] [--name N] [--receiver R]
  [--log-dir DIR] [--volume 0..1]`. The source id persists in `<config dir>/audio-suite/sender.conf`.
- Docs: architecture.md (crate table, sender diagram, M3 row) and protocol.md section 6.1 (choices the sender makes;
  nothing new on the wire).

## Golden test against the Swift sender
`tools/swift-golden generate-sender` drives the Swift `StreamFrameEncoder` and `RedundancyPacker` from BridgeCore.
The framing loop around them is a copy of `FrameConverter.emitCompleteFrames` + `RedundancyPackerBox`.
The test writes `crates/bridge-engine/tests/fixtures/swift_sender_golden.json`: 132 steps, 214 datagrams.
`tests/sender_golden.rs` replays the same input through `SenderFramer`.
- Byte-exact on aarch64 macOS: 214 datagrams (161 Opus, 53 PCM16, 9 on the WAN profile).
  - LAN profiles opus192/128/96 and PCM.
  - Gains 1, 0.5, 2.6 (clipping) and 0.
  - Silent stretches, a run restart, and a run restart in the middle of a WAN 20 ms group.
  - WAN standard and saver.
  - Odd chunk sizes (512, 441, 960, 128, 300, 1).
  - A sequence that wraps.
- Elsewhere the test compares the shape, and the PCM bytes exactly (libopus is bit-exact only on arm64 macOS).
- Mutations caught: dropping the clamp (step 53) and dropping the encoder reset on a run start (step 112).
- `compat-check.sh` regenerates the fixture and runs the test.
  It finds the Swift repo through `$MAC_AUDIO_BRIDGE`, else the sibling checkout, else the sibling of the main
  checkout (git common dir), so it also works from a worktree.
- Limits:
  - `FrameConverter` itself is not called; its loop is copied. The app target needs Xcode (`AVAudioConverter`,
    process tap), and this Mac has only the Command Line Tools.
  - Resampling is not compared: Swift uses `AVAudioConverter` and Rust uses `LinearResampler`. The difference
    shows only for a capture device that does not run at 48 kHz; the bridge device and the tone run at 48 kHz.

## Loopback tests (`tests/sender_loopback.rs`)
None of the tests depends on wall-clock rates:
- Tone → real UDP → M2 `UdpReceiver`: 800 frames on a manual clock in batches. Each batch waits until the receiver
  counts it. The test checks keepalives back, 0 duplicates and 0 zero frames.
- **Silence trap**: a device delivers 0.5 s, stops for 3 s, then delivers again (manual clock, a fake receiver that
  answers keepalives). The receiver gets a continuous sequence and sample time, more than 550 zero frames, Opus
  throughout, and one discontinuity (at the start).
- Control plane: `SenderService` plus the M2 `ControlClient`. It covers hello → status (name, `sourceTag`, quality),
  connect → `streamingToYou` and audio at the receiver, `setQuality pcm`, `setVolume 0.5`, PCM audio arriving,
  keepalives counted, and disconnect → stopped with no problem.
  It waits on states, with a 30 s deadline per condition.
- Link-local session: the same flow over `fe80::1%lo0` (macOS). See "Link-local IPv6 phones" above.
- Under load: the 4 tests ran 21 times, 3 processes in parallel, at a load average of about 15 on 10 cores.
  All 21 runs passed.

## Local check (this Mac, 2026-12-01)
`suite send --tone --quality opus128` and `suite receive --source 127.0.0.1:<port> --volume 0.03`, 36 s streaming,
debug build, on a loaded Mac with Mac Audio Bridge (Swift) running on 49001.
- The sender fell back to an ephemeral control port. The receiver connected by address, sent connect, and the
  sender streamed to "Loopcheck Rx 2DT9" at 127.0.0.1:49000 with the link `alive` (keepalive 0–19 ms old).
- Receiver: 7002 received, 6990 played, 0 lost, 0 late, 0 duplicates, 2 one-frame underruns, 8 concealed,
  0 device xruns.
- Sender: 182–209 frames/s (one-second windows), 0 zero frames, maximum pipeline tick gap 42.7 ms (load),
  340 MB/h at opus128 with LAN redundancy.
- Release build (the binary the procedure uses), `suite send --tone` (opus192), 20 s: 2959 received, 0 lost,
  0 late, 0 underruns, 0 concealed, maximum pipeline tick gap 8.5 ms.

## Capturing "iPhone (Mac Audio Bridge)" through cpal (investigation)
cpal 0.18.2 opens an output-only device for input through a process tap.
- `CATapDescription(processes: [], deviceUID: <device>, stream: 0)` with `exclusive = true` taps every process
  playing to that device. It uses an unmuted, private aggregate device (`src/host/coreaudio/macos/loopback.rs`).
  This is the same audio the Swift `DeviceAudioTap` captures.
- `default_input_config` fails on the device, so `CpalSource` uses the output config: 48 kHz, 2 ch, f32.

Probe (no drivers installed, no system setting changed): `suite send --device "iPhone (Mac Audio Bridge)"`
streamed to a muted local receiver while a throwaway cpal program played a 1 kHz tone at 0.05 to that device for
8 s. Mac Audio Bridge (Swift) was running, with no iPhone connected.
- **The capture works.** The sender reported `audioPlaying` while the tone played, with 0 ring drops. No permission
  prompt appeared: the terminal already had System Audio Recording, or did not need it. On a fresh machine the
  prompt is expected for the app that runs `suite`.
- **The tap delivers no callbacks while nothing plays to the device.** It started with the first sound and then
  kept delivering (zeros) after the tone stopped. Before the first sound, the sender clock streamed zero frames
  (161–203 per second), so the phone still gets a continuous stream. The silence trap test covers this case.
- The first seconds after playback started were not clean. Capture callbacks began within about a second of the
  tone (21:25:50–51), but `audioPlaying` stayed false for about 2 s. Then, as audio appeared (21:25:53), the tap
  delivered only 0.56 s of audio in one second, and the sender clock filled 78 zero frames (390 ms).
  The cause is not known. A candidate is the Swift app's own tap on the same device, which reconfigures when that
  device starts. The live test runs with the Swift app closed and notes any glitch at playback start.
- Telling "permission denied" from "nothing playing": both give zero frames.
  - Denied shows as `samplesCaptured` staying 0 while audio plays to the device.
  - Nothing playing shows as `samplesCaptured` 0 before the first sound, then rising with zero `audioPlaying`.
  The CLI does not yet say which case it is; the stats line shows the counters.

## Known differences from the Swift sender
- No Internet (WAN) path, no path failover, no mic return. Mic datagrams count only as liveness.
- Media keys and `micState` are accepted and ignored (TODO 3.7 / 3.6).
- The process tap and aggregate device are cpal's, not `DeviceAudioTap`'s. The Rust sender does not change the
  system output; the user picks "iPhone (Mac Audio Bridge)" as before.
- When 49001 is taken the listener moves to another port. Bonjour phones follow; Internet-mode phones, which dial
  49001, do not.
- A new source id: the phone sees the Rust sender as a different Mac from the Swift app.
- The bridge-core test-support copy of the stream encoder (`tests/support/stream_encoder.rs`) is kept. The
  production port in bridge-engine is separate; folding the copy into it is a follow-up.

## Commits
04bd823, b472fcd, f5a0e47, 368c785, c3015d1, a37088a, 9a2bbc1, a591689, b27b0e4, 62354df, d0972b3, 41b74a4,
9a567eb, 865af03, acda71a, 0c6160d, and the final report commit.

## iPhone live test (30 min), procedure
Goal: the unchanged iPhone app 0.7.0 plays this Mac's audio from the Rust sender for 30 min on Wi-Fi.
1. Quit the Mac Audio Bridge menu app (menu → Quit). This frees TCP 49001, avoids a second source with the same
   name, and removes the Swift tap from the device. The driver stays installed.
2. Build the sender in the worktree:
   `cd ~/Projects/audio-suite-wt/m3-macos-sender && CARGO_TARGET_DIR=~/Projects/audio-suite-wt/.target-m3 cargo build --release -p suite-cli`
3. Set the Mac's sound output to "iPhone (Mac Audio Bridge)" (Control Center → Sound, or System Settings → Sound →
   Output).
4. Start the sender:
   `~/Projects/audio-suite-wt/.target-m3/release/suite send --device "iPhone (Mac Audio Bridge)" --log-dir ~/audio-suite-m3-live`
   - Check the first lines: `capture: "iPhone (Mac Audio Bridge)" 48000 Hz, 2 ch, loopback ...` and
     `sending as "<computer name>" (control port 49001, ...)`. If the port is not 49001, step 1 did not take effect.
   - If macOS asks for System Audio Recording for the terminal app, allow it, press Ctrl-C and start the command
     again.
5. In a second terminal, run `~/Projects/audio-suite-wt/.target-m3/release/suite list --seconds 8`. Check that
   the iPhone's receiver (`_macaudiobridge._udp`, "<iPhone name> XXXX") is listed. The sender streams only to a
   receiver it can see. If the receiver is missing, the phone shows "This computer cannot see this iPhone's
   receiver yet" after Connect; note that and wait 30 s (the sender browses again).
6. On the iPhone (same Wi-Fi), open the app. The Mac appears under its computer name. It has a new source id, so the
   phone treats it as a new Mac. Pick it, or tap Connect.
   - Within a few seconds the sender's status line (every 5 s) shows `to: <iPhone name> ... | link alive`.
   - The phone shows the Mac as streaming.
7. Play audio on the Mac: music, plus a video to judge lip sync. Expect `audio` in the status line; `zero` grows
   only while nothing plays. The first seconds after playback starts may be silent or glitch (see the probe
   above); note it if it happens.
8. During the 30 min, do these and note the clock time of each:
   - (a) Change quality on the phone: 192 → 128 → 96 → PCM → 192.
   - (b) Change volume on the phone, including 0 and back.
   - (c) Pause the Mac audio for 2 min, then resume.
   - (d) Lock the phone for 2 min.
   - (e) Walk to the farthest room for 1 min and come back.
   - (f) Disconnect on the phone, then connect again.
   - Media keys from the phone are not implemented yet (3.7), so they do nothing.
9. Listen for gaps, clicks or drift. Note the clock time of anything audible.
10. After 30 min: press Ctrl-C in the terminal. Keep `~/audio-suite-m3-live/sender-stats.jsonl` and the terminal
   output, and note the phone's own stats screen if you used it.
11. Restore: set the sound output back, then start Mac Audio Bridge again.

Pass: no audible gap outside the actions in step 8.
- Each action takes effect on the phone. Quality and volume follow within a second.
- After a disconnect the stream stops; after connect it resumes.
- `sender-stats.jsonl` shows `link` `alive` and `sendErrors` 0 throughout, except during (d)–(e), where `reconnects` may grow.
- `maxTickMs` mostly under 10 ms.
