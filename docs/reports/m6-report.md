# M6 report: bt-idle

Branch `m6-bt-idle`.

## What was ported (bt-audio-idle-disconnect @ 9d89ad2)
| Swift | Rust | Notes |
|---|---|---|
| `IdleController.swift` | `controller.rs` `IdleController` | idle timer, whitelist-app suppression, grace window + notification, snooze on cancel, reconnect cooldown floor, sleep pause / disconnect-on-sleep, force disconnect, remaining-seconds for UI. `DispatchSourceTimer`s become deadlines fired by `tick()` on an injected `audio_io::Clock` (virtual time in tests). |
| `SettingsStore.swift` (`GlobalSettings`, `DeviceSettings`, `AppRule`, effective timeout, `isMonitored`) | `settings.rs` | JSON keys stay camelCase, missing keys default, so a macOS settings file loads. Persistence (debounced file save) is not ported, it is host code. |
| `AudioMonitor.swift` (state logic only) | `playback.rs` `PlaybackDetector` | confirm window, blip ignore, initial emit, device-change cancel. CoreAudio listeners stay out (platform input). |
| `BluetoothManager.swift` | `backend/` | `BtBackend` trait; macOS `IOBluetoothDevice closeConnection` via `objc2` (`backend/macos.rs`, 5 messages); Linux BlueZ (`bluez.rs` logic + `bluez_zbus.rs` D-Bus); Windows `notify_only.rs`. |
| `AppRunningMonitor.isAnyRunning` | `AppMonitor` trait, `NoApps` | no process-list implementation yet. |
| (new) | `SilenceCounter` | peak-threshold + hold-frames counter turning audio blocks into the `running` flag, for platforms without an "is running" property. Not in the Swift source. |

Not ported: UpdateChecker/updates UI, menu bar, login item, settings window, logging, notification delivery (`Notifier` trait only).

## Divergence from Swift
- After the grace timer fires, its handle is cleared. Swift kept the fired source in `graceTimer`, so a cancel tapped after the disconnect counted as pending and started a snooze. Test: `cancel_after_the_disconnect_fired_does_not_snooze`.
- **Deliberate difference (live test 2026-12-01):** after a disconnect we performed, the device is held: it is not monitored and gets no countdown until playback is confirmed again (`audio_playback_changed(true)` clears the hold). Swift only floors the next timeout by the reconnect cooldown (60 s) and then disconnects again, so headphones that reconnect by themselves are dropped in an endless loop; the original has no other rule (`IdleController.swift:121-126` cooldown floor, `:202` `lastDisconnectAt`, `:211-213` remaining; nothing else reads it). Tests: `self_reconnect_after_our_disconnect_does_not_start_a_countdown`, `playback_after_reconnect_resumes_the_normal_countdown`, `user_reconnect_followed_by_playback_behaves_normally`, `failed_disconnect_does_not_hold_the_device`. Trade-off: a user-initiated reconnect also gets no countdown until something plays (it cannot be told apart from a self-reconnect).
- A single `tick()` fires the idle deadline and starts the grace window from the tick time (as Swift does at timer-fire time); the grace deadline is fired by a later tick.

## Test mapping
The Swift repo has one test file, `UpdateCheckerTests.swift` (12 tests). It tests the self-updater, not idle logic. There are NO Swift tests for IdleController, AudioMonitor or BluetoothManager, so a 1:1 port of tests was only possible for the settings tests; the idle/playback tests are new and pin each branch of the Swift code.

| Swift test | Rust |
|---|---|
| testOldSettingsFileKeepsValuesAndGetsUpdateDefaults | settings::old_settings_file_keeps_values_and_gets_defaults |
| testUpdateFieldsRoundTrip | settings::update_fields_round_trip |
| the other 10 (SemanticVersion, release parsing, digest, DMG asset, SHA256, HTTP errors) | not ported (updater out of scope) |

New tests: settings 4, playback 10 (8 detector, 2 SilenceCounter), bluez 5 (fake `BluezApi`), notify_only 1, controller 21 (virtual clock, integration test `tests/controller.rs`), backend wrappers 3 (`ExcludeByName`, `DryRun`), `macos_input` 7 (fixture-based, see below), CLI flag parsing 2.


## Gates
- `cargo test --workspace`: 513 passed, 0 failed (follow-up; was 508 after M6).
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/check-targets.sh`: OK on all five targets, including `-p bt-idle` (iOS `bridge-opus` step ran too) (the script now includes `-p bt-idle` in the five-target loop, so the zbus and objc2 code is checked per target).

## macOS input (`crates/bt-idle/src/macos_input.rs`)
- Declares the five CoreAudio calls it needs directly (`AudioObject{GetPropertyDataSize,GetPropertyData,SetPropertyData,AddPropertyListener,RemovePropertyListener}`, framework-linked), so no new dependency. CFString values are read through `objc2_foundation::NSString` (toll-free bridged, Get rule gives a retained object).
- Watches `kAudioDevicePropertyDeviceIsRunningSomewhere` on every output device whose transport type is Bluetooth (`blue`) or BluetoothLE (`blea`), plus `kAudioHardwarePropertyDevices` and `kAudioHardwarePropertyDefaultOutputDevice` on the system object. This differs from Swift (default device only): playback to the speakers does not keep idle headphones connected, and a headset that is not the default output is still covered. Several devices combine with "any busy wins" (`any_running`).
- Mapping to the IOBluetooth address: CoreAudio UID `AA-BB-CC-DD-EE-FF:output` is parsed and compared with `addressString` (separator and case insensitive). BLE devices whose UID is not an address fall back to a name that is unique among connected devices. Unmapped outputs are still watched. [Likely: classic headsets use the address UID; not yet seen on hardware.]
- Listeners run on a HAL thread, only send an `Event` into an mpsc channel and return. `kAudioHardwarePropertyRunLoop` is set to NULL first; without it a command-line process (no running main run loop) gets no callbacks. The host thread also re-reads the properties every second and re-scans devices and IOBluetooth connections every 5 s, so a missed notification costs at most a second; a connect or disconnect is noticed on that poll (no IOBluetooth notification is registered).
- The logic stays on the fake clock in tests; the host loop uses `SystemClock`.
- Tests without hardware: transport classification, UID/address parsing and rejection, address mapping and name fallback, running-flag combination, fourcc constants against the header values.

## `suite bt-idle`
`suite bt-idle [--minutes N] [--grace S] [--exclude NAME]... [--dry-run]` (defaults 10 min, 30 s). `--exclude` hides devices whose name contains NAME (case-insensitive) from both monitoring and disconnecting (`ExcludeByName`, also tested). `--dry-run` wraps the backend in `DryRun`: the grace window and the notice run as usual and the log says `DRY RUN: would close the connection to <address>`, `closeConnection` is never called. Every state change is logged with a local timestamp; while idle a countdown line is printed every 30 s. Ctrl-C stops it. Settings are not read from a file yet (defaults plus the flags; confirm window 6 s, snooze on cancel 300 s, cooldown 60 s). On other platforms it exits with a message.

Cancel in this build: there is no notification UI, so "cancel" is starting playback during the grace window (this clears the notice and the countdown, as in Swift). The snooze path (`cancel_pending_disconnect`, 300 s) is covered by the controller tests only and cannot be triggered from the CLI yet.

## Dry run on this Mac (no headphones)
Bluetooth was off. `suite bt-idle --dry-run --minutes 1` (release build) listed 8 output devices (EV2450, Mi monitor, SMI USB Audio, Background Music x2, MacBook Pro speakers [default], Microsoft Teams Audio, the Mac Audio Bridge virtual device), all classified `other`; `connected Bluetooth audio devices (IOBluetooth): none`; it reported `Bluetooth output idle`, then ran quietly until Ctrl-C and exited cleanly. No Bluetooth permission prompt appeared (no device to query). This proves the CoreAudio enumeration, classification, channel loop and shutdown, not the Bluetooth mapping or listener callbacks on a real device.

## Silence detection per platform
- macOS: done as above (`macos_input`).
- Linux: PipeWire sink-node state (running vs idle/suspended) feeding `update`; or `SilenceCounter` over a `pipewire` monitor capture from `audio-io`.
- Windows: WASAPI loopback (`wasapi-loopback`) into `SilenceCounter`; disconnect is notification-only (no public API drops the audio profile; `BluetoothSetServiceState` is out of scope).
- The host loop (macOS version in `apps/cli/src/bt_idle.rs`): platform input -> `PlaybackDetector::update` -> `IdleController::audio_playback_changed`; `tick()` once a second, `recompute_monitored_state()` when the connected list changes.

## Not verified live
- macOS `IOBluetoothDevice` calls (compiled and linked; never run against a device; first call may trigger the Bluetooth permission prompt; `closeConnection` result on real headphones).
- CoreAudio listener callbacks on a Bluetooth device, and the UID-to-address mapping on real hardware.
- zbus BlueZ code compiles for Linux (`cargo check` cross), never run against bluetoothd; `GetManagedObjects` value decoding is untested.
- Windows backend: only the fake-tested notification path; no device lister.
- No PipeWire/WASAPI input yet.

## macOS live-test procedure
Build: `cargo build -p suite-cli --release`; binary `target/release/suite`. Run from Terminal.app or iTerm (the first call may show a Bluetooth permission prompt for that app: allow it). Use `--minutes 2 --grace 15` for a short cycle (the 6 s playback confirm window and the 60 s reconnect cooldown are fixed defaults).
1. Pair and connect the headphones; confirm they are the output (or any output: the monitor watches all Bluetooth outputs). Start `suite bt-idle --dry-run --minutes 2 --grace 15`. Expect in the first lines: the headphones listed as `output device: ... Bluetooth`, `connected Bluetooth audio devices (IOBluetooth): <name> (<address>)`, and `watching Bluetooth output: <name> (address <address>)`. If the address says `unmapped`, report the printed uid.
2. Play audio for 30 s. Expect `DeviceIsRunningSomewhere changed ... Some(true)`, then about 6 s later `playback confirmed on a Bluetooth output` and `state: playing, no countdown`.
3. Stop playback. Expect `... Some(false)`, `Bluetooth output idle`, `state: idle, disconnect in 120s`, then a countdown line every 30 s.
4. At 2 min expect `state: grace window, disconnect in 15s` and the `notice:` line, then `DRY RUN: would close the connection to <address>`. The headphones stay connected (dry run).
5. Cancel path: repeat 2 and 3, and during the grace window start playback. Expect `playback confirmed` (6 s later) and `state: playing, no countdown`; no DRY RUN line.
6. Excluded device: restart with `--exclude "<part of the headphone name>"`. Expect no countdown at all (`state: no countdown ...`) and no DRY RUN line after 3+ minutes of silence.
7. Real disconnect: restart without `--dry-run`, play 30 s, stop. Expect the headphones to drop after about 2 min + 15 s (macOS Bluetooth menu shows them disconnected) and the log to show `connected Bluetooth audio devices: none`. Note whether macOS reconnects them by itself.
8. Optional: reconnect within 60 s; the next countdown should not start below the remaining cooldown.
9. Sleep the Mac mid-countdown is not wired in this build (no sleep notification input); skip.
Report with the log: the uid and address lines from step 1, whether step 2 needed the 1 s poll (a `Some(true)` event missing before `playback confirmed` means the listener did not fire), and the `closeConnection` outcome in step 7.

## Live test 2026-12-01 (macOS)
Setup: Mac with AirPods 4 (ANC) worn in the ears; Terminal; real binary built from `main` at fa232ec. Device names, addresses and logs stay private (not in the repo).

Steps and results:
1. Dry run (`--dry-run --minutes 2 --grace 15`): OK. CoreAudio device mapped to the Bluetooth address, the `DeviceIsRunningSomewhere` listener fired, the countdown ended in `DRY RUN: would close ...`.
2. Cancel path: playback during the grace window cancelled the countdown. OK.
3. Real run (`--minutes 2 --grace 15`): the headphones disconnected at the end of the grace window and the next scan logged `connected Bluetooth audio devices: none`. OK.

Problems found:
- **A**: the log had no line with the result of `IOBluetoothDevice.closeConnection`. Fix: `BtBackend::disconnect_outcome` returns a `DisconnectOutcome` (success, not found, already disconnected, or failed with the `IOReturn` code on macOS / the D-Bus error text on BlueZ). The new `LogDisconnect` wrapper reports every real request; `suite bt-idle` prints `disconnect <address>: success` or `... failed: closeConnection returned IOReturn 0x...`. Tests: `log_disconnect_reports_the_inner_outcome`, `disconnect_outcome_names_the_reason` (BlueZ fake).
- **B**: the worn AirPods reconnected by themselves 8 s later, the tool started a new countdown, and without playback it would have disconnected them again about 2 minutes later, in a loop. Fix: the hold described under "Divergence from Swift". The state log line for this case reads `no countdown (... or waiting for playback after our disconnect)`.

Note: headphones that are worn reconnect on their own, so this feature is most useful for headphones that were taken off but left out of the case. With the hold, worn headphones are disconnected once and then left alone until audio plays on them again.

Not re-run after the fixes: a second live pass (the new `disconnect ...` log line and the hold were verified with fakes only).

Open gap: the Linux (BlueZ) live test was not run, the host has no Bluetooth. The `Device1.Disconnect` result logging and the hold logic are covered by fake tests only.
