# M6 report: bt-idle

Branch `m6-bt-idle` (based on 487f7a6), local, not pushed. HEAD: see the hand-off message.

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
- A single `tick()` fires the idle deadline and starts the grace window from the tick time (as Swift does at timer-fire time); the grace deadline is fired by a later tick.

## Test mapping
The Swift repo has one test file, `UpdateCheckerTests.swift` (12 tests). It tests the self-updater, not idle logic. There are NO Swift tests for IdleController, AudioMonitor or BluetoothManager, so a 1:1 port of tests was only possible for the settings tests; the idle/playback tests are new and pin each branch of the Swift code.

| Swift test | Rust |
|---|---|
| testOldSettingsFileKeepsValuesAndGetsUpdateDefaults | settings::old_settings_file_keeps_values_and_gets_defaults |
| testUpdateFieldsRoundTrip | settings::update_fields_round_trip |
| the other 10 (SemanticVersion, release parsing, digest, DMG asset, SHA256, HTTP errors) | not ported (updater out of scope) |

New tests: settings 4, playback 10 (8 detector, 2 SilenceCounter), bluez 5 (fake `BluezApi`), notify_only 1, controller 21 (virtual clock, integration test `tests/controller.rs`).
bt-idle total: 22 unit + 21 integration = 43 tests.

## Gates
- `cargo test --workspace`: 345 passed, 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/check-targets.sh`: OK (iOS `bridge-opus` step skipped, no Xcode, as in M1). The script lists packages explicitly and does not include `bt-idle` (workspace edits were limited); `cargo check -p bt-idle --target x86_64-unknown-linux-gnu` (builds zbus) and `--target x86_64-pc-windows-msvc` were run by hand and pass. Suggested later: add `-p bt-idle` to the first loop in the script.
- Note: `docs/architecture.md` still lists a planned `bt-control` row; `bt-idle` is its delivery and the row can be dropped at merge.

## Silence detection per platform
- macOS: CoreAudio `kAudioDevicePropertyDeviceIsRunningSomewhere` on the default output device (what Swift uses). Not implemented in Rust yet: `audio-io` has no such property reader (it has sink/source/capture traits, no device-activity flag). M6 live testing needs a small CoreAudio listener feeding `PlaybackDetector::update(running, now)`; or `SilenceCounter` fed from the `macos-tap` capture.
- Linux: PipeWire sink-node state (running vs idle/suspended) feeding `update`; or `SilenceCounter` over a `pipewire` monitor capture from `audio-io`.
- Windows: WASAPI loopback (`wasapi-loopback`) into `SilenceCounter`; disconnect is notification-only (no public API drops the audio profile; `BluetoothSetServiceState` is out of scope).
- The host loop is: platform input -> `PlaybackDetector::update` -> `IdleController::audio_playback_changed`; call `tick()` about once a second (or at `next_deadline()`), `recompute_monitored_state()` on connect/disconnect events.

## Not verified live
- macOS `IOBluetoothDevice` calls (compiled and linked on macOS only; never run against a device; first call may trigger the Bluetooth permission prompt; `closeConnection` result on real AirPods/headphones).
- zbus BlueZ code compiles for Linux (`cargo check` cross), never run against bluetoothd; `GetManagedObjects` value decoding is untested.
- Windows backend: only the fake-tested notification path; no device lister.
- No CoreAudio/PipeWire/WASAPI input exists yet.

## macOS live-test procedure
There is no binary yet; step 1 is a throwaway example in `crates/bt-idle/examples/` (about 30 lines) wiring `MacBluetooth` + a CoreAudio running-flag reader + `IdleController`, with a printing `Notifier`.
1. Pair and connect real Bluetooth headphones; allow the Bluetooth permission for the terminal on the first prompt.
2. Settings: `global_timeout_seconds = 120` (N = 2 min), `pre_disconnect_grace_seconds = 15`, `playback_confirm_seconds = 6`, `reconnect_cooldown_seconds = 60`. Run the example with logging of every state change.
3. Play audio for 1 minute: expect "playing" after ~6 s, no countdown. Pause: expect the idle countdown to start (remaining ~120 s and decreasing).
4. Resume playback during the countdown: expect the countdown to clear.
5. Stay silent for 120 s: expect the pre-disconnect notice, then after 15 s the headphones disconnect (macOS Bluetooth menu shows them disconnected) and `disconnect` returns true.
6. Reconnect the headphones within 60 s: expect the next countdown to be at least the remaining cooldown, not 120 s from zero.
7. Cancel during the grace window: expect a 300 s snooze.
8. Per-device exception: set `custom_timeout_seconds = 30` for the headphones and `enabled = false` for another device; check the 30 s timeout and that the disabled device is untouched.
9. Sleep the Mac mid-countdown: expect timers paused (default) and restarted on wake.
