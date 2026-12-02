# M3.1 report: macOS sender (steps 3.1 and 3.4)

> The Swift mac-audio-bridge code now lives in this repository under `apple/mac-audio-bridge`, and `compat-check.sh` builds the Swift side from there; the `$MAC_AUDIO_BRIDGE` / sibling-checkout lookup described below no longer exists.

Branch `m3-macos-sender` from main `3d67947`. The sections up to "Commits" describe the code as of `acda71a`; the
live-test sections at the end and "Self-review" describe the code changes made after it.
Status: **built and tested locally; the 30-min iPhone live test is open**: a 14-min run on 2026-12-01 found an
endpoint flap, and a 30-min run on 2026-12-02 heard cuts from zero frames inserted after pipeline stalls; both are
fixed (see the live-test sections at the end, after the procedure), and the 30-min run has to be repeated.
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
  macOS at `acda71a`; the Mach time-constraint policy since the 2026-12-02 fix) and a control thread (server events, browse, liveness, a 1 Hz pass, `sender-stats.jsonl`).
  The UDP target is chosen by `receiver_endpoint` (changed after the live test, see below): LAN before tailnet,
  within a kind the control-session IP before the browsed `_macaudiobridge._udp` addresses; picked once per
  target and kept until the liveness check says Reconnect, which moves to the next address that has not timed out. The port is the browsed one (49000
  until it resolves).
- **Capture** (`audio-io::CpalSource`): cpal input devices, or an output device given by name, which is captured as
  a loopback (on macOS 14.6+ a Core Audio process tap of that device, see below). Mono is doubled; channels past
  the second are dropped.
- **Link-local IPv6 phones**: a phone's control session can arrive over `fe80::…%en0`. The audio target keeps
  that scope id: only IPv4-mapped addresses are rewritten, and the browsed port is combined with the session
  address without dropping the scope.
  Browsed link-local addresses carry no scope, so they are skipped and the session's scoped address is used.
  Sends the socket refuses are counted and shown as `SEND ERRORS n` in the status line and as `sendErrors` in
  the stats.
  A test runs a whole session over `fe80::1%lo0`; with the scope dropped, it fails (no audio arrives).
- **Discovery**: on Apple, advertising waits up to 2 s for the daemon's reply and reports the registered name, so a
  conflict rename ("Name (2)") reaches `status.name`.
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
  sender streamed to a test receiver at 127.0.0.1:49000 with the link `alive` (keepalive 0–19 ms old).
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
- The audio target is chosen from the browse results by the sender (`receiver_endpoint`); Swift hands the
  Bonjour service to Network.framework. Both keep it until a liveness timeout; neither uses the control peer for
  audio while a browsed LAN address exists.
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
10. After 30 min: press Ctrl-C in the terminal. Keep `~/audio-suite-m3-live/sender-stats.jsonl`, `sender-events.jsonl` and the terminal
   output, and note the phone's own stats screen if you used it.
11. Restore: set the sound output back, then start Mac Audio Bridge again.

Pass: no audible gap outside the actions in step 8.
- Each action takes effect on the phone. Quality and volume follow within a second.
- After a disconnect the stream stops; after connect it resumes.
- `sender-stats.jsonl` shows `link` `alive` and `sendErrors` 0 throughout, except during (d)–(e), where `reconnects` may grow.
- `maxTickMs` mostly under 10 ms.

## Live test 2026-12-01 (14 of 30 min)
Rust `suite send` (HEAD 0085d74) to the iPhone app 0.7.0 on Wi-Fi, 23:28–23:42. The user heard no audible
problem. **The 30-min criterion is not met yet**: the run was stopped after 14 min to fix what it showed. The rest
of the procedure (actions (c)–(f), 30 min total) has to be repeated on the fixed build.

Timeline (from `sender-stats.jsonl`, one line per second):
- 23:28–23:33: clean. The endpoint stayed on the phone's LAN address; quality and volume changes from the phone
  applied at once.
- 23:33:18: the phone's Wi-Fi was turned off. Keepalives stopped, the liveness check reconnected 11 times, and TCP
  keepalive closed the control session after ~5 s (phones 0). 23:33:52: Wi-Fi back, keepalives resumed, but the
  phone did not reopen the control session until the user opened the app and connected by hand (~23:37).
- From 23:37:25: the `endpoint` field alternated, ~10 s on the phone's LAN address and ~2 s on its Tailscale
  address, every ~12.1 s until the end. Each switch reset the link to "connecting" while keepalives were ~10 ms old;
  `reconnects` stayed 11, so the liveness path was not involved. Three short stretches of `waiting` (23 of 286
  lines) with phones 1 in between.
- One tick gap of 231 ms (148 ms the second before) at 23:39:55, followed by catch-up bursts (271/268 datagrams per
  second instead of 200). Other maxima 10–85 ms; the criterion says "mostly under 10 ms".

### Finding 1: the audio endpoint followed the control session (fixed)
Root cause, Mac side (proven): `resolve()` in `sender_service.rs` (0085d74, lines 439–456) preferred the peer
address of the phone's control session, and `apply_state` (lines 459–485) re-ran it on every 20 ms control poll,
calling `UdpSender::set_target` whenever the answer changed. A hello on a new session from the same phone closes the
older session (`sender_control.rs` lines 233–243, as in Swift `SenderController+Remote.swift:51-58`), so whenever
the phone's session moved between its LAN and its Tailscale address, the audio moved with it. `phones` stayed 1
on every line because the new hello closed the old session in the same instant. The browse cannot have supplied the
Tailscale address: the phone's mDNS records list only its LAN and link-local addresses.

Phone side (inferred; no log shows which client dialled): the ~2 s / ~10 s rhythm matches the iOS app's retry
delays, 2 s for a Mac seen by Bonjour and 10 s for a Mac known only by its tailnet address
(`Apps/Receiver-iOS/Sources/SourcesModel.swift:95-97, 482-503`). The likely source is a second phone-side client:
the phone still holds the Swift app's source (a different source id) with this Mac's tailnet address, learnt from
the Swift app's status (`tailnetAddresses`). Port 49001 on this Mac is now served by the Rust sender, so that client
reaches it over Tailscale every ~10 s; its hello closes the LAN session, and the LAN client reconnects 2 s later and
closes it in turn. The iOS app applies whatever status answers to the source id it dialled
(`SourcesModel.swift:433-440`) and asks it to release when another Mac is active (`SourceArbiter.swift:181-186`),
which would also explain the `waiting` stretches. The new `sender-events.jsonl` (session open/close with address
kind, hello, connect, disconnect, release, endpoint changes) will settle this in the next run. Removing the
cross-talk needs an iOS change (drop or rebind a client whose status carries another source id); this branch does
not touch the Swift repo.

Fix (`bridge-engine::receiver_endpoint`, used by `sender_service`), following Swift's `UDPSender`, which connects to
the Bonjour service (`UDPSender.swift:314-319`), ignores an unchanged target (`:93-95`) and re-resolves only on a
liveness reconnect (`:291-295`):
- Address preference: the kind decides first, LAN before other before tailnet (Swift uses a tailnet address only
  as a failover, `PathFailover.swift:10-13`, so a LAN path wins whenever both reach the phone). Within a kind the
  session's address comes first: the phone just reached this Mac from it, a multi-homed receiver can browse with an
  address that is unreachable from here, and only the session's link-local IPv6 address carries a scope id. Then
  the browsed addresses, IPv4 before IPv6.
- `set_target` only when the stream target changes (including a stop, which now clears the socket's target; before,
  the status kept showing the last address after a stop), when the liveness check says Reconnect, while the target
  has no address yet, and once from a tailnet address to a LAN one that has not timed out. Nothing can switch back
  and forth.
- A Reconnect marks the current address as timed out and moves to the best one that has not (Swift `pathFailed`);
  when all have, it starts again from the best. So a stale browsed LAN record (mDNS records live for an hour) gives
  way to a tailnet session after one 3 s timeout, instead of being re-picked forever.
- A reproduction test replays the 23:37 pattern on a virtual clock (alternating tailnet/LAN sessions every 12.1 s
  for 120 s, re-resolves with varying address sets, 20 ms polls): on the old policy it made 21 `set_target` calls,
  now 1. Nine more tests cover the first resolve with a tailnet session, the one-way move to the LAN, link-local
  fallback, stop, an unresolved target, a liveness reconnect, a LAN session against an unreachable browsed LAN
  address, a reconnect skipping the address that timed out, and a dead browsed LAN address giving way to the
  tailnet session (the last three failed on the first version of the fix, which ranked browsed before session). The loopback test now also checks that the endpoint
  clears on stop.

### Finding 2: no automatic control reconnect after Wi-Fi came back (cause not established)
From the Swift source: the Mac sender never reconnects anything; it only listens and advertises
(`ControlServer.swift`: an `NWListener` with the `_macaudiosrc._tcp` service and TXT `v`, `id`, recreated only when
the listener fails). The iOS app reconnects by itself: after a disconnect it retries after 2 s, but only while the
Mac is seen by Bonjour or has known tailnet addresses (`SourcesModel.swift:482-503`), and a Bonjour result for a Mac
without a client opens one at once (`SourcesModel.swift:368-377`). The Rust sender registers the same service with
the same TXT keys through the same daemon (`DNSServiceRegister`, all interfaces), so on a return to the same LAN the
phone's own browser has to see the Mac again. In this run it evidently did not: keepalives resumed at 23:33:52 but
no session opened for about 3.5 min. Why is not established; nothing missing on the sender side was found, and
`sender-events.jsonl` will show in the next run whether and from where the phone dialled.
The one difference is that Swift puts its own tailnet addresses into every status (`SenderController+Remote.swift:241`,
refreshed at 1 Hz), which lets the phone retry over Tailscale while Bonjour cannot see the Mac. The Rust sender does
not send them, on purpose: that is Internet mode (3.6), and the phone would store this Mac's tailnet address under a
second source id, the same cross-talk as in finding 1 in the other direction when the Swift app runs again.

### Finding 3: the 231 ms tick (not proven ours; parity applied)
`maxTickMs` is measured on the pipeline thread (`pipeline_loop`, the gap between consecutive 2.5 ms ticks). Nothing on
that thread blocks: it reads the capture ring (lock-free), encodes, and sends with `send_to`. It takes three
mutexes for short reads (settings, the link target per datagram, the report every 100 ms); none is held across I/O.
In the same second the control thread's 1 Hz pass was ~60 ms late (its largest delay of the run) and the capture's
delivered sample count dipped, then rose by the same amount, so three threads stalled together, which points to the
machine (it was under load) rather than a lock. That is not proof, so the priority was aligned with Swift:
- The pipeline thread already ran user-interactive (Swift's frame converter queue, `FrameConverter.swift:203`); the
  call's result is now read back (`qos_class_self`) and a test checks it.
- The other holders of those mutexes ran at default QoS: the UDP receive threads (Swift: the user-interactive
  `UDPSender` queue, `UDPSender.swift:51`) and the control thread (Swift: the main actor). Both now run
  user-interactive, so a default-QoS thread holding a lock cannot delay the tick.

### Gates after the fix (uncommitted tree on 0085d74)
- `cargo test --workspace`: 543 passed, 0 failed, on the first version of the fix (sum of every `test result`
  line, doc tests included; the 340 above was counted on acda71a and the workspace has grown since, M4–M8 crates
  included). The final version was checked with `cargo test -p bridge-engine` (74 passed) and clippy; the
  workspace run was not repeated because the user asked for no audio on the Mac overnight.
- Fail-first: on the old policy 5 of the first 7 `receiver_endpoint` tests failed (the repro made 21 `set_target`
  calls instead of 1); the 3 dead-address tests failed on the first version of the fix.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/compat-check.sh`: OK; regenerated fixtures unchanged (first version; the fix touches no wire format)
- `scripts/check-targets.sh`: OK (cpal for Linux skipped on this Mac; first version)

### Open
- The full 30-min run on the fixed build (procedure above), with `sender-events.jsonl`.
- iOS: a client whose status carries another source id should be dropped or rebound (finding 1); Swift change, not
  in this repo.

## Live test 2026-12-02 (30 min)

The Rust sender streamed the bridge device's loopback to the iPhone receiver app for 30 minutes on a heavily loaded
Mac (load average around 140). The network was clean: no reconnects, the link alive throughout, keepalive age under
75 ms, no ring drops, 2 send errors in one second. The listener still heard cuts and clicks; the Swift sender on the
same Mac, phone and Wi-Fi plays without them. So this was a Rust regression, not just machine load.

### What the stats showed
- Every second with `maxTickMs` above ~60 ms also had `zeroFrames`, about one per 5 ms of the gap (260 ms → 51,
  480 ms → 96, 550 ms → 110), and in those seconds `frames` was the normal ~200 **plus** the zero frames.
- Capture was not short: over the 30 minutes the device delivered 48,000 samples/s per channel and the sender sent
  real (non-zero) frames for 47,997 samples/s. Nearly 800 zero frames (about 4 s of silence) were inserted **on top
  of** audio that was also sent, up to 96 (480 ms) at once. Each burst is an audible gap, and because it lengthens
  the stream by the same amount, the receiver's small jitter buffer is then expected to overflow and drop audio.
- 26 of the 31 seconds with a gap over 65 ms had zero frames, so the thread stalled inside a pass more often than
  it woke up late.
- Not faults: ~400 packets/s for 13 s near the start was the phone switching quality to PCM for those seconds. A
  PCM frame and its redundant copy do not fit in one 1,200-byte datagram, so each frame goes out as two datagrams;
  the frame count stayed at ~200/s. The 88k/107k alternation of `samplesCaptured` per second was a sampling
  artefact: the pipeline published its counters every 100 ms, which is ±9,600 samples on the 1 Hz line.

### Root cause
`pipeline_loop` read the clock at the start of a pass, and `SenderCore::tick` stamped "the device delivered at
`now`" after it drained the ring. When the pass stalled between the two (preempted, or waiting for one of the three
mutexes it took), the drain sent the whole stall's audio, but the delivery was stamped with the pre-stall time. The
next pass found the ring empty for a moment (the next callback was a few ms away). The starvation rule (a device
silent for over 60 ms gets zero frames on the sender's grid, meant for a loopback that delivers nothing while
nothing plays) then saw the full stall as device silence and back-filled it. The Swift sender has no starvation
rule: it only ever sends what the tap delivered, so a stall costs it latency, not silence.

### Fix
- `SenderCore::tick_with_clock` reads the clock again after the drain and judges starvation from that moment, so
  only silence the pipeline actually saw counts. A silent device is still filled (those tests unchanged).
- The pipeline thread no longer waits for a lock: settings and the report go through `try_lock` with a cached copy,
  and the UDP target is cached and refreshed through an atomic generation plus `try_lock` (Swift reads gain and
  encoding from atomics). The counters are published on every pass, which removes the 100 ms sampling artefact.
- The pipeline thread now runs the Mach time-constraint policy (period 2.5 ms, computation 1.25 ms, constraint
  2.5 ms), falling back to user-interactive QoS. This goes further than Swift, as hardening for a loaded machine.
- New stats field `maxTickBodyMs` (the longest pass), so the next live test can tell a stall inside a pass from a
  late wake-up.

### Tests
- `a_stall_inside_a_pass_is_not_filled_with_zero_frames`: passes that stall for 60, 260 and 480 ms after they
  start. With the old timestamp it fails with 163 zero frames; with the fix it has none, and every captured sample
  goes out exactly once.
- `a_late_pass_sends_the_backlog_without_zero_frames`: a 480 ms late pass sends its 96-frame backlog and nothing
  more.
- `a_realtime_thread_reads_back_its_time_constraint_policy`: reads the policy back on macOS (a fresh thread is
  timeshare).
- `the_target_cache_follows_set_target_and_never_waits_for_the_lock`: a held link lock does not block the refresh.

### Open
- The 30-minute iPhone run on this build, compared against `maxTickBodyMs` and the Swift sender. Without it, the
  unit tests prove only that zero frames are no longer inserted. They do not prove the pacing is now as steady as
  Swift's.

## Self-review (2026-12-02)
A self-review of the whole branch, fixed in this branch:
- The control listener's writes time out after 1 s. Before, a phone that stayed connected but stopped reading could
  block the control thread once the socket's send buffer filled (status, liveness and Ctrl-C all stalled). The write
  also no longer holds the sessions lock, so a slow phone does not stall the other sessions' readers.
  A unit test fills the buffer of a peer that never reads.
- A capture failure now reaches the phones as `status.problem`, and, as with Swift's `failureMessage`, the stream
  goes on. The first status of a new run no longer carries the previous run's data rate.
- `suite list --devices` lists input devices too (the capture error message points there).
- `SenderService::start` no longer leaves the pipeline thread running when it fails after spawning it, and a failed
  reader-thread spawn closes its session.
- Documented differences from Swift: `audioPlaying` only while streaming, "This computer" in the receiver problem.
- Comments that no longer matched the code were corrected.

