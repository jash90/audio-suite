# M7b report: per-app volume and EQ (macOS)

Branch `m7b-macos-apps`. New crate `crates/app-audio`, an "Apps" tab in the tray app
(`apps/desktop`). The crate is clean-room; see [clean-room.md](../clean-room.md), section M7b.

## Verification status

- **Unit tests** (pure logic, every target): grouping, settings, presets, the mixer state machine
  (driven by a fake audio system), the renderer, and the worker thread.
- **One read-only run on this Mac:** process and device enumeration (`snapshot()`, through
  `list_apps`).
- **Implemented but never executed:** everything in `src/macos/tap.rs`. That is tap creation, the
  aggregate device, the IOProc, the mute switch and teardown. Their first run is the live test
  below; no audio was played and no tap was created during development.

## What is implemented

- **App list.** Core Audio process objects grouped into apps by bundle id (`exe:<name>` for a
  process without one). The name comes from the outermost `*.app` in the executable path, so a
  browser's audio helper shows under the browser's name.
  - The tray lists apps that played during this session, plus apps with a live tap.
  - Audio Suite's own process is never listed or tapped.
- **Per app:**
  - volume 0–100 %, with gain `volume²`;
  - mute;
  - EQ preset: Flat, Bass boost, Bass cut, Treble boost, Voice, Loudness;
  - Reset.
  - Settings are stored per bundle id in `app-audio.json`, next to the tray's `desktop.json`.
    Neutral entries are never written. A broken entry is skipped; the rest of the file still
    loads.
- **Neutral means untouched.** An app at 100 %, unmuted and Flat gets no tap at all. Nothing
  changes for any app until the user moves a control.
- **Tap per app.** The tap is a `CATapDescription` stereo mixdown of the app's process objects.
  It is private and mutes the app's own output.
  - The tap feeds a private aggregate device. Its main sub-device is the device the app was
    playing to: the single device all its processes use, or else the default output.
  - One IOProc on the aggregate runs tap input → EQ → gain → limiter (`crates/dsp`) → device
    output.
  - Mono and multichannel outputs work, and so do outputs with one buffer per channel.
- **Realtime path.**
  - Parameters reach the callback through atomics only.
  - Gain and EQ changes are smoothed by the dsp stages (10 ms), so a slider drag does not click.
  - A muted app starts silent; it does not fade out from full volume.
  - The limiter keeps the output at or below full scale when an EQ boost would clip.
  - `tests/no_alloc.rs` counts 0 allocations in 360 render calls, with preset, gain and output
    switches applied inside the callback.
- **Changes are followed by a worker thread.** It polls every 40 ms and does a full refresh about
  once a second.
  - The tap is rebuilt when the app's process objects, its output device or that device's sample
    rate change. This covers an output-device change and a coreaudiod restart.
  - The tap is dropped when the app quits or returns to neutral.
- **IO only while the app plays**, plus 5 s. A paused app does not keep the output device running.
  The Bluetooth idle timer (`bt-idle`) watches "running somewhere" on that device, so this matters.
  While IO is stopped, the tap stays and the app stays muted.
- **Failure handling.**
  - A tap that cannot be created or started, or whose callbacks stop for 2 s, is dropped. This
    gives the app its own output back. The error shows on the app's row, and the tap is retried
    after 10 s or on the next change.
  - An output with a microphone of its own is refused before any tap exists (see Design
    choices). Nothing is retried while it stays the output; the row shows why.
  - Quitting (tray Quit, Cmd+Q, app exit) releases every tap. The tray's "Stop Sending and
    Receiving" leaves the Apps stage alone.
- **No leaks.** Taps and aggregate devices are created private ("not persistent across launches
  of the process that created it", `AudioHardware.h`), so a crash cannot leave them behind.
  Inside the process, `Drop` runs stop → IOProc → aggregate → tap.

## Capture permission (TCC)

`NSAudioCaptureUsageDescription` was already in `Info.plist`. Its text now also names the Apps
tab. No entitlement is needed (the app is not sandboxed). macOS has no public API to read the
status, so it is inferred:

- **Probing.** Until a tap has delivered one non-zero sample in this session, new taps are made
  without muting the app and their callback writes silence. If the permission is missing, the
  app keeps playing as before, and nothing goes silent or doubles.
- **Granted.** The first non-zero sample switches every tap to muting the app and enables the
  processed output. Taps made later mute at once.
- **No audio.**
  - Condition: a playing app gave 8 s of tapped audio that was only digital silence.
  - Then every tap is dropped and the tab says how to allow "System Audio Recording" in System
    Settings, with a Retry button.
  - False positive: an app that plays digital zeros for 8 s on the very first try. Retry clears
    it.
- **Errors.** If macOS reports the denial as an error status instead, the row shows it and the
  app is not tapped.

## Composition with the sender (unverified, live-test step 1)

- **What is known.** The sender captures the output device through cpal 0.18's loopback. That is
  a device-bound tap on the device's UID with an empty exclusion list and `Unmuted` behaviour:
  every process playing to that device, Audio Suite included.
- **The intended path.** When "iPhone (Mac Audio Bridge)" is the output, a processed app is
  played by Audio Suite's aggregate device to that same device. So the sender captures the
  processed audio, and the iPhone gets the app at its per-app volume and EQ.
- **Unknown 1.** Does the sender's device-bound tap still see the muted app's original stream?
  The headers say a muted tap sends "no audio from the process to the audio hardware". They do
  not say whether another tap on the device still captures it. If it does, the phone hears the
  app twice: once raw, once processed. The live test decides.
  - If doubled, the mitigation is to have the stage exclude the processed apps from the sender's
    capture. That means replacing cpal's loopback with our own device tap built with
    `initExcludingProcesses:andDeviceUID:withStream:`, outside this milestone.
- **Unknown 2.** Does the order matter (sender started first or Apps first)? Untested.

## Design choices

- **FFI via `objc2-core-audio` 0.3**, the generated mirror of Apple's headers. It is already in
  `Cargo.lock` through cpal, at the same versions. No struct layouts are written by hand.
  - The IO callback is a plain C function pointer (`AudioDeviceCreateIOProcID`), so no
    blocks or dispatch queues are needed.
  - Changes are detected by polling from one worker thread. Property listeners would call back on
    Core Audio threads, and polling keeps all state on one thread.
- **Pure logic behind traits.**
  - `AudioSystem` and `TapControl` are the backend.
  - `AppSettingsStore` is the settings persistence.
  - The mixer, catalog (grouping, output choice, diffing), settings, presets, renderer and service
    run on every target. The macOS module is about 600 lines, a third of it comments.
- **`CATapMuted` rather than `MutedWhenTapped`.** IO stops while an app is idle, so the app is
  silent for up to one 40 ms poll plus the IO start when it begins to play.
  - `MutedWhenTapped` would instead let that start through unprocessed: for a muted app, an
  audible blip every time.
  - The safety that `MutedWhenTapped` gives is covered otherwise: the start and callback watchdog,
    the permission probe, and the fact that taps die with the process.
- **Outputs with a microphone of their own are refused.** This applies to a headset whose
  output and input are one device. The aggregate then has several input streams, and the headers
  do not say which one is the tap.
  - Reading the wrong one would play the microphone to the output and would be taken as
    "permission granted".
  - Starting the headset's input would also switch a Bluetooth headset to its call profile.
  - So the app gets no tap and stays untouched, with an error on its row. Lifting this needs a
    live check of the stream order.
  - The check reads the output device's own input streams (`kAudioDevicePropertyStreams`, input
    scope), so it runs before the tap exists. A tap may mute the app at creation; a check on
    the finished aggregate would silence the app for as long as that tap lived, and a timed
    retry would repeat it every 10 s.
  - The mixer refuses from its snapshot, so nothing is created or retried while the device
    stays the output, and Retry is not offered for it. `CoreAudioTap::create` re-reads the
    device first as a second check. A count that cannot be read counts as refused.
- **The mute switch is read back.** After the probe switches a tap to muting, the tap's
  description is read back. A switch that reported success but did not apply counts as a failure,
  and the tap is rebuilt muted.
- **Presets.** The filter shapes come from the cookbook; the values are this project's own round
  numbers. The highest band is the Loudness high shelf at 7 kHz, so every preset is valid from
  16 kHz (a Bluetooth headset in its call profile) up.

## Limits

- **Output device.** An app whose processes play to several devices at once is sent to the
  default output.
- **Volume.** Only attenuation, 0–100 %; there is no boost above 100 %.
- **Outputs with inputs.** Such an output (a headset as one device, possibly AirPods) is not
  supported yet; see Design choices.
- **Muted app whose IO never starts.** If is-running-output never turns true for a muted
  process, the app stays silent and no watchdog sees it, because the watchdog only covers
  running IO. Live test step 3 checks this. The fix would be `CATapMutedWhenTapped`, a
  one-line change in `mute_behavior`.
- **Rendering assumptions.** The IOProc assumes Float32 buffers, the HAL's canonical IOProc
  format. Tap audio is rendered at the aggregate's (output device's) rate, and drift compensation
  is on for the tap.
- **Start latency.** A tapped app that starts playing loses up to about 40 ms plus the IO start
  (it is muted, not loud).
- **Probe.** The permission probe resets each launch, so the first tapped app plays unprocessed
  until its first non-zero buffer arrives (normally one IO cycle).
- **App list.** It is per bundle id. Helper processes with their own bundle id are their own
  entry, shown under the parent app's name.
- **Sleep and wake.** If IO callbacks stop for 2 s (for example across a system sleep), the
  watchdog drops the tap. The app then plays unprocessed until the retry 10 s later.

## Gates (on the pushed commit)

- `cargo test --workspace --no-fail-fast` (after merging main at bc52fda): 775 passed, 0 failed (after the review fixes). `app-audio` adds 47 unit tests,
  plus the harness-less `no_alloc` binary, which passes.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/check-targets.sh`: exit 0. `app-audio` is now in the pure-crate line, so it is checked
  for aarch64-apple-darwin, aarch64-apple-ios, aarch64-linux-android, x86_64-unknown-linux-gnu
  and x86_64-pc-windows-msvc. The Core Audio module compiles out everywhere but macOS. cpal for
  Linux is skipped as before (not a Linux host).
- `scripts/compat-check.sh`: OK. The regenerated `swift_golden.json` (a single JSON line) came out
  different and was restored to the committed version, since no Swift source changed.
- `node --check` on `apps/desktop/ui/app.js` and `apps.js`: OK. `apps/desktop` has no frontend build or tests
  (static UI).
- Mutation check, by hand and then reverted: one `Vec::with_capacity` in `AppRenderer::render`
  made `no_alloc` fail with 360 counted allocations.
- Mutation check, by hand and then reverted: disabling the mixer's headset refusal made
  `an_output_with_a_microphone_is_refused_before_any_tap_exists` and
  `a_tap_is_dropped_when_its_output_gains_a_microphone` fail.
- Manual smoke, read-only: `cargo run -p app-audio --example list_apps` enumerated 47 process
  objects, their bundle ids, names and output devices. No tap was created and nothing was
  played. After the review fixes it reads the device's own input streams: the default output
  (an output-only virtual device) reported `Some(0)`, so it is accepted.
  Tap creation, IO and the permission prompt are left to the live test.

## Live-test steps (with the user)

Prepare: build and run the tray app from this branch (`cargo tauri dev` in `apps/desktop`, or a
bundle). Keep the speaker volume low for steps that play audio.

1. **Sender interplay first.**
   - Select "iPhone (Mac Audio Bridge)" as the output and start sending to the phone.
   - Play music in a player app and set it to 50 % and Bass boost in the Apps tab.
   - Expected: the phone hears the app quieter, with more bass, and only once. Listen for a
     doubled or comb-filtered sound.
   - Then mute the app: the phone must go silent for that app only.
2. **Permission.**
   - First tap of the session: if macOS asks for System Audio Recording, allow it. The row's dot
     turns green once the processed audio plays.
   - Revoke the permission in System Settings and relaunch the app. Set a volume: the app must
     keep playing as before, and within about 8 s the tab must show the hint and a Retry button.
3. **Volume, mute, EQ on the speakers.**
   - Drag the slider: no clicks. Mute and unmute: no pops. Switch presets while playing: no
     clicks.
   - Pause the app for more than 5 s, then play again: the processed audio must come back. If it
     stays silent, the muted app's running flag did not flip (see Limits).
   - At the moment the dot turns green (the probe switching to muting), listen for a doubled
     sound. It must not last beyond that moment.
4. **Output change.**
   - While a processed app plays, switch the output (speakers ↔ headphones).
   - Expected: the audio follows within about 1 s, and the per-app setting stays.
   - Last, at low volume: switch to a headset with a microphone of its own (Bluetooth). Pass:
     the app's row shows "the output device has a microphone of its own ...", the app plays
     normally, the mic indicator stays off, and there is no mic sound in the headset.
   - Keep playing on that headset for at least 30 s, after the permission is already
     confirmed (dot was green on the speakers): the app must not drop out, not even briefly.
   - `cargo run -p app-audio --example list_apps` marks such a device "(refused ...)".
5. **Idle.** Pause the app. After about 5 s, the output device should show as not running in
   Audio MIDI Setup (and bt-idle's timer should start).
6. **Quit and crash.**
   - Quit from the tray: every app plays normally again.
   - Run again, set an app to 30 %, then `kill -9` the Audio Suite process.
   - Expected: the app's audio returns at full volume. No "Audio Suite app audio" aggregate
     device remains in Audio MIDI Setup.
7. **Reset.** Press Reset: the row's dot goes grey and the app is untouched again.
   `app-audio.json` drops the entry.
8. **Read-only check without the tray.** `cargo run -p app-audio --example list_apps` lists the
   apps, whether they play and the output each would use. It creates no tap.
