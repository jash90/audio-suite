# M5 report: macOS tray app (Tauri 2), v1

Branch `m5-macos-tray`, stacked on `m3-macos-sender` (PR #6).
Decision 2026-12-02 (user: "all apps in Rust where possible"): the Tauri 2
desktop app, planned for Windows and Linux, now covers macOS too. Only
macOS is in scope here. Windows and Linux are paused, but nothing in the
code is macOS-only except the activation policy and `Info.plist`.

## What was built

| Part | Where | What |
|---|---|---|
| Engine accessor (separate commit) | `crates/bridge-engine` `sender_control.rs`, `sender_service.rs` | `LocalCommand` (volume, mute, quality, receiver pick) and `SenderService::command`. The commands are validated like the phone's: volume is clamped, and only LAN qualities are accepted. Phones get the new status. Picking a receiver by name lifts a phone's pause, like the Swift "Resume streaming"; "automatic" does not lift it. The control thread's `run()` takes one more channel. `SenderStatus` gains `session_bytes` and `megabytes_per_hour`. 2 new tests. |
| App core | `apps/desktop-core` (`suite-desktop-core`) | No Tauri. `AppCore` holds the commands the UI calls, as plain functions over three traits: `Engine` (the facade), `SettingsStore` and `LoginItem`. `model` holds the serializable views. `settings` holds the JSON settings, written to a temporary file and then renamed. `live::LiveEngine` is the real engine. |
| Live engine | `apps/desktop-core/src/live.rs` | Uses the same calls as `suite send --device` and `suite receive --source`. cpal streams are not `Send`, so one worker thread owns every session, and the handle passes jobs to it. mDNS browsing starts only when the window first asks for the Mac list. The capture, sockets and advertisements open only on Start / Play. Identity is shared with the CLI (the same `sender.conf` / `receiver.conf`, through a `#[path]` include of `apps/cli/src/identity.rs`). |
| Tray shell | `apps/desktop` (`suite-desktop`, binary `audio-suite`) | Tauri 2.13: tray icon (template image, drawn for this repo), popover-style window (no decorations, always on top, placed under the icon, hides on blur), Accessory activation policy plus `LSUIElement` in `Info.plist` (no Dock icon), tray menu (Open, Stop sending and receiving, Quit), autostart plugin (LaunchAgent; the app calls `enable`/`disable` only when the toggle changes; off by default). Each `#[tauri::command(async)]` only locks `AppCore` and forwards. The commands run off the main thread, so opening a device never freezes the tray. The tray's Stop and Quit also take the core lock on a thread of their own (Quit exits only after the shutdown), so a slow start cannot freeze the menu. |
| UI | `apps/desktop/ui` | Plain HTML/CSS/JS, no bundler or node (`withGlobalTauri`). Two tabs (Send, Receive) and a footer (Launch at login, Quit). Follows light and dark mode. The UI polls `get_state` once a second, and only while the window is shown. |

### Send tab
- Status card: "Not sending", "Sending as <name>" (waiting, with a hint), or "Streaming to <receiver>" with the device and whether audio is playing. The dot is green when the link is alive or idle, amber while connecting or waiting, and red on no response.
- Send from: Default input, Inputs, then Outputs ("what plays there", captured as a loopback). The Mac Audio Bridge output is marked "recommended". Changing the device restarts a running sender and keeps its mute. A saved device that is not connected stays in the list as "<name> (not available)"; Start is refused with an error (no fall back to the default input, the saved pick is kept). The device list is cached in the core and enumerated again when the window opens and on every Start that names a device (no device-change notification is wired yet), not on every poll.
- Start / Stop.
- Stream to: Automatic (the phone decides), or a visible receiver. The pick is kept even when that receiver is not visible.
- Quality: Opus 192/128/96, PCM (LAN choices).
- Volume slider and Mute. Mute lasts for the session only, as on the phone.
- Stats while sending: connected phones, link state, packets/s, kB/s, MB this session, ≈ MB/h.
- Warnings: the capture device failed; another sender holds the control port (`suite send` or Mac Audio Bridge running, see Gaps); datagrams refused.

### Receive tab
- Macs on the network. This computer's own sender is tagged "this Mac" (TXT `id` equals our source id).
- Play here / Stop / "Play <other> instead". This starts a receiver that follows the default output, advertises `_macaudiobridge._udp`, opens the control connection once the Mac is seen, and sends `connect` after the first status (as `suite receive --source`). Stop sends `disconnect`.
- Status: connecting, connected (waiting, or the Mac streams elsewhere), or playing, with the output device, the end-to-end latency in ms and "no audio arriving".
- Latency (Low / Balanced / Safe). The jitter buffer is sized at start, so a change restarts a running receiver. Volume.

### Settings
Stored in `~/Library/Application Support/audio-suite/desktop.json`:
- capture device, quality, send volume, receiver pick;
- the last Mac, receive volume, latency;
- launch at login.

A missing, broken or hand-edited file falls back to sane values, and nothing is written until a setting changes.

## Screenshots (description)
Taken from a debug build in dark mode, with `AUDIO_SUITE_OPEN_WINDOW=1` (this opens the window at launch without taking the focus; it exists for UI checks like this one). The screenshots are not committed: they show this machine's names.
- **Menu bar:** the five-bar template icon sits among the other status items, tinted like them. It disappears when the app quits. The process runs as `UIElement`, with no Dock icon (checked with `lsappinfo`). Before the window opens, it has no network sockets (checked with `lsof -i`).
- **Send tab (idle):**
  - a grey dot with "Not sending / Pick what to send, then Start";
  - "Send from: Default input", a blue "Start sending" button;
  - "Stream to: Automatic (the phone decides)", "Quality: Opus 192 kbit/s";
  - the Volume 100% slider with Mute (disabled while idle);
  - footer: "Launch at login" (unchecked) and Quit.
- **Receive tab:**
  - "Not playing";
  - "Macs on the network" lists the Mac running the live `suite send`, tagged "this Mac" (found by mDNS within about 3 s);
  - "Play here" stays disabled until a Mac is picked;
  - Latency Balanced, Volume 100%.

The first screenshot showed the stats block while idle (CSS `display: grid` beat the `hidden` attribute). This is fixed: `[hidden] { display: none !important; }`.
Not exercised: Start sending and Play here (no audio, no streaming), and the launch-at-login toggle (it would write a LaunchAgent).

## Tests and gates
- `cargo test --workspace`: 577 passed, 0 failed. New tests:
  - `suite-desktop-core`: 17 (14 for the command layer against a fake engine, memory settings store and fake login item; 3 for settings: file round trip, broken or partial file, launch at login off by default);
  - `bridge-engine`: 2 (local commands; a local pick resumes after a phone's pause, "automatic" does not).
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/check-targets.sh`: OK. The Android workspace line now excludes `suite-desktop` and `suite-desktop-core`, as it already excluded `suite-cli`.
- Command-layer tests cover:
  - nothing starts, saves or touches the login item at launch;
  - settings feed the start requests and are saved;
  - live changes reach a running sender only;
  - bad values are refused and change nothing;
  - a failed start leaves the sender stopped;
  - a device change restarts only a running sender;
  - the rates and warnings in the sender view;
  - receiver start, volume and Mac switch;
  - a latency change restarts the receiver once and only on a real change;
  - launch at login goes through the login item, and a refusal keeps the old value;
  - shutdown stops both sides.
- `Cargo.lock`: only additions (Tauri and its dependencies). No locked version of an existing crate changed.
- Smoke launch (debug binary; quit by its PID; the live `suite send` kept running):
  - the menu-bar icon appeared, no Dock icon;
  - an AX press on the status item hid the open window, and a second press showed it again, placed under the icon;
  - the Send and Receive tabs rendered.
- Not run: the tray menu (Open / Stop / Quit), and hide-on-blur. Also unknown: whether the window takes the key focus after a real click on the icon. When the AX press opened it, the frontmost app did not change, so a click elsewhere may not hide it until the icon is clicked again.

## Gaps
- **Not live-tested.** Following the task rules, no audio was played and no stream was started from the app. The receiver socket (UDP 49000) and the sender's control port (TCP 49001) were never bound during development.
- **The app sender and `suite send` must not run together.** They share `sender.conf`, so both advertise the same source id. The app warns when the preferred control port is taken, but it cannot stop the other process.
- The receiver always follows the default output; there is no output device picker yet. It refuses no device, because the default never resolves to the bridge's virtual device (audio-io falls back to a real output).
- Internet mode and the Manual address: closed, see "Internet mode and media control" below (what remains is listed there).
- Now Playing and phone media commands: closed, see the same section. Still missing: media keys on the Mac and a microphone section.
- The popover is a plain undecorated window, not an `NSPopover`: it has no arrow and no vibrancy (that would need `macOSPrivateApi` or a native plugin).
- The UI layer (HTML/JS) has no automated tests. Only the Rust state and command layer is tested.
- The bundle is signed and notarized only by the local release script on a Mac that has the Developer ID certificate and a notarytool profile. CI does not build it. The System Audio Recording and Local Network permissions are granted per signed binary, so a `cargo run` build and the installed app each ask once.
- Windows and Linux: not built. Tauri on Linux needs webkit2gtk, so `scripts/check-targets.sh` excludes both desktop crates from the Android workspace check (documented there). The desktop crates are host-only, like `suite-cli`.
- CI: the `core` job on Windows and Linux runs `cargo test`/`clippy` with `--exclude suite-desktop` (no `icon.ico`, no gtk/webkit2gtk packages there); `suite-desktop-core` is still built and tested on all three OSes, and the Tauri shell on macOS-15.

## Internet mode and media control

Branch `m5-tray-internet-media`, on `main` after the M3.7 merge.

### What changed
| Part | Where | What |
|---|---|---|
| Engine hooks (separate commit) | `crates/bridge-engine` `sender_service.rs`, `receiver_path.rs`, `now_playing.rs` | `SenderService::choose_host(Option<SocketAddr>)` and `SenderServiceConfig::stored_host`: the Swift `chooseHost` of the Manual address, now with a port (`ReceiverPath::set_host_port`; the port defaults to 49000, and a change reconnects). `SenderStatus` gains `tailscale` (the last poll), `host_target` and `media` (`MediaStatus`: can control, problem, Now Playing as the phones get it). `MediaLink::can_control()`. From the review fixes: `SenderService::selection()` (`SenderSelection`: the receiver picked by name, the chosen host, a generation, and whether a pick from this computer is still pending), published as soon as the choice changes, and `SenderService::stop()` returning the final one; `SenderController::selected_receiver` and `chosen_host`. No new decision logic: the selection, the path failover and the media relay are the M3 ones. |
| Live engine | `apps/desktop-core/src/live.rs` | The app's sender now runs like `suite send`: with the Tailscale probe (own tailnet addresses, direct or relayed path) and with the platform media system unless media control is off. The window's Tailscale line has its own `TailscaleMonitor`, which starts at the first poll of the window and is read without blocking. Nothing polls before the window opens. |
| Tailscale line | `apps/desktop-core/src/app.rs` | While sending, the line uses the sender's own poll (`SenderStatus::tailscale`) once it has answered. Otherwise it uses the window's monitor. |
| Settings | `apps/desktop-core/src/settings.rs` | `manualAddress` (stored as `ip:port`), `useManualAddress`, `mediaControl` (on by default, like `suite send`). The file is now read field by field: a field with the wrong type falls back alone and no longer resets the whole file. A hand-edited address that does not parse is dropped, and then `useManualAddress` is turned off. |
| Commands | `apps/desktop-core/src/app.rs`, `apps/desktop/src/main.rs` | `use_manual_address(text)` checks the text, saves it and points a running sender at it. `use_receivers()` goes back to the receivers, restores the saved pick and keeps the address. A receiver pick ends the manual address. `set_media_control(on)` restarts a running sender and keeps its mute. `get_artwork(key)` returns the picture as a `data:` URL, so the JPEG stays out of the 1 Hz state. The sender status carries only an `artwork_key`; the bytes sit behind `SenderService::artwork()` / `Engine::sender_artwork()` and are fetched once per key, so a status clone does not copy the picture. `activity()` and the running checks use `sender_running()` / `receiver_running()` and build no snapshot. |
| UI | `apps/desktop/ui` | The Send tab gains an **Internet** card and a **Media control** section. The Internet card shows the Tailscale line (on / not running (reason) / not installed / checking) and, while streaming, the path ("Wi-Fi (LAN)", "Tailscale, direct", "Tailscale, relayed", "Internet", prefixed with "Manual address, " when the manual address is used). Below it: the Manual address field with Use, an "in use" or "chosen" tag, and "Back to receivers on the network". "Stream to" says when the manual address replaces it. Media control has a toggle ("Phone controls this Mac's player"), a Now Playing card (artwork 48 px, title, artist · app · playing or paused) and a line that says whether the phone's play / pause / next / previous reach the player or mute instead, with the adapter note when it is missing. A poll does not overwrite the address while it is being typed. |

The Manual address accepts an IP address (a phone's Tailscale `100.x.y.z` or `fd7a:…` address, or its LAN address), optionally followed by `:port` (IPv6 as `[ip]:port`); without a port it uses 49000. Names are refused with a message. Port 0, unspecified, multicast and broadcast addresses are refused as well. `suite send` has no address option. The engine's Host target only streams to IP literals (no DNS on the control thread), so the field accepts only what the engine can reach.

### Tests
- `suite-desktop-core` (now 62, up from 27 on `main` with the tray tests of #17):
  - settings: defaults, a file from before these fields, one wrong field falling back alone, non-object files, hand-edited addresses, the address parser;
  - model: base64 `data:` URL, every Tailscale state mapped explicitly (`Unknown` and `ProbeFailed` never show as on), path kinds and labels, the artwork key;
  - commands: a bad address changes nothing; the address and media flag reach the next start; a port-less address gets 49000; the order of choose-host and receiver pick on a running sender; back to automatic sends no pick; the Internet view (Tailscale, path, manual); a selection from before a manual pick keeps it, a phone's Connect ends it and the next restart starts with no host, a paused sender keeps it; media on by default, the adapter note asked again on window open and not on polls; a phone's Connect becomes the saved receiver pick (a poll saves it once, a restart and the next launch stream to the phone), also before the phone's receiver is seen (which ends the manual address too); a Connect the engine has not even processed before a device change, a media toggle, Stop or Quit is saved and used by the restart, with and without the manual address; a selection from before the user's own pick keeps that pick; a Connect just after the user's pick, or just before it, ends as the engine ordered them, for receivers and the manual address, with and without a poll before the stop; an engine that stalls for 30 s with the user's pick pending never saves the stale selection, nor does a stop during the stall; a Connect with an empty or blank receiver name is saved as automatic (and ends the manual address), never as a pick; a chosen host keeps the saved receiver, and the automatic step between "Back to receivers" and its pick is not followed; a failed save still sends the pick, the address and "Back to receivers" to the engine and shows the error until a write succeeds, also for a Connect and while idle; a sender without its media system shows the engine's reason, plus the install hint when the adapter is missing, said once when both are the same sentence; the toggle restarts only a running sender and keeps the mute; Now Playing and artwork (key changes, stale keys, the picture not in the polled JSON, problem, no media system); settings loaded at start.
- `bridge-engine`:
  - `receiver_path`: a host on a chosen port, an unchanged port is no reconnect, `None` goes back to 49000;
  - loopback `a_chosen_host_and_port_is_streamed_to_without_discovery`: a stored host on the receiver's ephemeral port streams with no Bonjour, `choose_host(None)` stops and choosing it again streams again;
  - `sender_media`: the status carries the media state that a tray reads;
  - `sender_control` `the_selected_receiver_is_the_pick_a_phone_or_this_computer_made`: a phone's Connect and a local pick are the pick, a receiver used only because it is the one visible, a hello, a chosen host and "automatic" are not, a release keeps it; a chosen host is reported and a Connect clears it;
  - `sender_control` `a_connect_without_a_receiver_name_is_automatic_never_an_empty_pick`: as Swift, such a Connect goes automatic and drops a chosen host;
  - loopback `the_service_streams_to_a_receiver_that_connects_and_follows_its_commands`: the selection is empty with two receivers and no pick, names the phone's receiver (generation 1) by the time the phone hears it is streamed to, not a second later, and keeps it after its Disconnect;
  - loopback `a_phone_connect_or_a_pick_right_before_the_stop_is_in_the_final_selection`: `stop()` returns the phone's Connect, a pick and a chosen host sent just before it, none pending (the receivers are loopback sockets on ephemeral ports).
- Gates:
  - `cargo test --workspace`: 705 passed, 0 failed (577 at the first M5 report, plus M3.7, #17 and this branch);
  - `cargo clippy --workspace --all-targets -- -D warnings`: clean;
  - `scripts/compat-check.sh` and `scripts/check-targets.sh`: OK (no wire format change).
- Smoke launch (debug binary, quit by its PID):
  - the window rendered both new sections: the Internet card with the real Tailscale state, and Media control after scrolling;
  - `desktop.json` was not written;
  - the only sockets were mDNS (UDP 5353), with no 49000 or 49001.

### Review fixes (PR #16)
- **The manual address follows the engine.** A phone's Connect selects the phone's receiver in the engine and drops the chosen host, but the setting stayed on, so "Stream to" still said the address was used, the tag said "chosen", and the next restart (device or media toggle) sent the stream back to the address. Now, when a running sender streams to a target that is not the host, the app turns `useManualAddress` off and saves it (the address itself stays saved). The app reads this from the engine's selection (second round below), on every poll and from the final selection at Stop, Quit and every restart. A sender that streams nowhere (paused by a phone) keeps the address, unless the engine's selection changed. The hint under "Stream to" shows while the address is in use, or while it is chosen and the sender streams nowhere. Doing this in the app, not only in the window, fixes the hint, the tag, restarts and the next launch at once. Restarts follow the engine's receiver too (next item).
- **A phone's Connect becomes the "Stream to" pick.** The engine selected the phone's receiver but did not report it, so the saved pick still named the previous receiver, and the next restart (device or media toggle) or launch went back to it. The engine now reports its pick (the receiver picked by name at start, on this computer, or by a phone's Connect; a receiver used only because it is the one visible stays automatic). When it names a receiver other than the saved pick, the app saves it as the pick, as the Swift sender does on Connect (`selectReceiver` writes it to its defaults; `suite send` keeps nothing between runs). A named pick also means the engine dropped the chosen host, so the manual address is turned off in the same pass, even before the phone's receiver is seen and anything streams. The settings are written only on a change. A chosen host keeps the saved receiver for "Back to receivers". The first version read this from the once-a-second status with a 2 s window after the app's own picks; the second round below replaced both.
- **The media note is fresh.** The adapter note was asked once per app session. It is now asked again whenever the window opens (`refresh_devices`, which the window calls on show and focus), so installing the adapter while the app runs clears the note the next time the window opens. Polls still do not ask. A variable such as `AUDIO_SUITE_MEDIAREMOTE_ADAPTER` set in a shell does not reach a running app; it needs a relaunch. A running sender whose media system failed to start now shows that error (`SenderSnapshot::media_error`) instead of the generic "Media control is not available.", followed by the install hint when the adapter is missing (second round).
- **The address field resyncs.** Escape, "Back to receivers", and leaving the field without Use now show the saved address again and clear the "invalid" mark. Clicking Use keeps the focus in the field (`mousedown` is prevented, since WebKit does not focus a button on click), so the typed text is applied rather than reset. Focus that moves from the field to Use with the keyboard and then elsewhere resets it too. A blur caused by the whole window losing focus keeps the text. There is no JS test harness; `app.js` was checked with `node --check` only.

### Review fixes, second round (PR #16)
- **The engine publishes its selection at once and hands over a final one.** A phone's Connect less than about a second before Stop, Quit or a restart was lost: the app read the engine's pick from the status, which the sender rewrites once a second, so the settings kept the old pick and the restart streamed to the old receiver or host. The tests missed it because the fake engine changed its status at once. Now `SenderService` publishes a `SenderSelection` (receiver, chosen host, generation) in its own lock right after the control thread applies a pick or a phone message, before the replies to the phones go out, so a phone that stopped reading (the 1 s write timeout) cannot delay it. `SenderService::stop()` returns the final selection: after the stop flag, the control thread applies the picks and phone messages already queued (no replies are sent and no media command is carried out), and the app saves that before the next start. A restart (device change, media toggle) now stops, follows the final selection, saves, and only then starts; Stop and Quit follow it the same way.
- **The app's own picks are tracked, not timed.** A phone's Connect within 2 s after the user's own pick, followed by a stop inside those 2 s, dropped the engine's newer choice, and a control loop stalled for more than 2 s (two phones that stopped reading) let the window expire into a save of the stale pick. The 2 s window is gone. Each pick the app sends (a receiver, automatic, a host, back to receivers) takes a ticket in the service; the selection says `pending` until the control thread has applied the last one. The app ignores a pending selection (its own pick replaces it) and otherwise follows only a new generation, which the engine bumps whenever the receiver or the host changes, whoever changed it. A Connect before or after the user's pick ends as the engine ordered them, however long the engine stalls.
- **A Connect without a receiver name.** A phone whose hello names no receiver makes the engine automatic and drops a chosen host, as Swift's `selectReceiver("")`. The engine never reports an empty pick, and the app trims the name again. It saves automatic (no pick, manual address off), so settings and engine agree; it never saves an empty name as a pick.
- **The media note shows both.** With the adapter missing, the note was only the engine's reason ("Media control unavailable: mediaremote-adapter not found …"), which hid where the app looks for the adapter. It is now the reason followed by the install hint. Off macOS both say the same sentence, which is shown once.
- **A failed save no longer keeps a pick from the engine.** `select_receiver`, `use_manual_address` and `use_receivers` returned before telling the engine when the settings could not be written, so the pick lived only in the app's memory. Every command now applies the change, sends it to a running sender, and keeps the write error in `UiState::save_error`. The window shows it on the existing error line, without the 6 s auto-hide, until a write succeeds; a command that worked no longer clears it, and a command's own error shows for its 6 s, then the save error comes back. There is no JS test harness: `node --check`, plus a hand-run timeline of that line with fake timers. A Connect that cannot be saved shows it the same way.
- The race tests use a fake engine that models the control loop: picks and Connects queue until it runs, the stop applies the queue, and the status is set separately. Mutations checked: ignoring the stop's final selection fails the restart / Stop / Quit and ordering tests, dropping the `pending` check fails the stall test, saving the untrimmed name fails the empty-name test, and showing only the engine's reason fails the media test. In `bridge-engine`, removing the publish on a phone message fails the two loopback tests, and removing the drain of this computer's picks at stop fails the stop test (a race against the 20 ms control poll, so not on every run).

### Review fixes, third round (PR #16, self-review after the rebase onto #17)
- **The final selection is written once.** A restart wrote the settings twice when the engine's final selection changed them (once while following it, once with the device), and a media toggle three times. Stopping now takes the final selection into the settings without writing; the restart writes it with the device or the toggle, and Stop and Quit write only when it changed. The restart / Stop / Quit test counts the writes, and a second `shutdown` (Quit, then the exit event) writes nothing.
- **A refused media restart keeps the running mode.** The toggle was saved before the restart, which a capture device that went away refuses while the sender runs on with the old mode. The restart now saves it, and a refused one keeps the old value.
- **Pick tickets from any thread.** `SenderService` took a ticket and sent the pick in two steps, so picks from two threads could reach the control thread out of order and leave `pending` wrong. The ticket is now taken and sent under one lock. The app sends from one worker thread, so it was not reachable there.
- **The error line after a command that worked.** With a save error set, a command that worked left an older command error on the line for its 6 s. It now replaces it with the save error at once.
- A test pins that a restarted engine counts generations from 0: a Connect it applies before its first poll is followed, although its generation equals the last one seen before the restart.
- The tray poller still uses the light `AppCore::activity()` path from #17; Internet mode and media control are unchanged by the rebase.

### Screenshot (description)
Debug build, `AUDIO_SUITE_OPEN_WINDOW=1`, idle (no sender started). Not committed, because it shows this machine's names.
- Under Volume, the Send tab shows the Internet card (a green dot and "Tailscale is on: the phone can be reached over the Internet.").
- The Manual address field is empty, with its placeholder, Use, and the hint.
- After scrolling, the Media control section is visible: the toggle is on, followed by the "On: once sending ..." line. There is no adapter note, because an installed Mac Audio Bridge provides the adapter.
- The footer (Launch at login, Quit) stays pinned at the bottom while the panel scrolls. The first screenshot had lost it: `body` used `min-height: 100vh`, so the whole page scrolled. It now uses `height: 100vh` with `main { min-height: 0 }`.
- Not exercised in the window: typing an address and pressing Use (that would write the real `desktop.json`), the media toggle, Start, and the Now Playing card. The command layer tests cover these.

### Remaining gaps
- No Tailscale MagicDNS names in the Manual address. The Swift sender lets the system resolve them. Here the engine would need a resolver off the control thread, or a lookup in the Tailscale peer list (`InternetMode::addresses_for_host` exists but only serves the claim).
- The Swift picker's list of Tailscale peers ("<name> — via Tailscale, online") and "Forget" for remote receivers are not in the window. "Stream to" lists only receivers found by Bonjour, plus the saved pick marked "(not visible)". A receiver the engine knows only by its tailnet addresses can still be streamed to: as the saved pick, automatically when it is the only one, or through the Manual address.
- No Internet quality picker on the Mac. The phone sets it, and the Mac follows.
- While sending, two `tailscale status` pollers run: the window's (every 30 s) and the sender's (10 s while streaming).
- mediaremote-adapter is still not bundled (bundle branch). Without it, Now Playing stays empty. The note in the window says where the app looks.
- Media keys on the Mac and a microphone section: not done.
- Two engine paths have no engine-level test: the drain of phone messages at stop (the loopback test waits for the Connect before it stops), and a selection reported `pending` (only the app's fake engine reports it). Both need a hook to stall the control thread.
- Not live-tested (rules of this task): no stream was started, no media command was sent to a player, and UDP 49000 and TCP 49001 were never bound.

### Live-test steps (Internet mode and media)
1. Stop `suite send`, then start the app (`cargo run -p suite-desktop`). On the Mac and the phone, sign in to the same tailnet. The Send tab should read "Tailscale is on".
2. **Cellular via Tailscale.** On the phone, turn off Wi-Fi and keep Tailscale on. In the app, type the phone's Tailscale address (for example `100.64.0.10`; find yours in the Tailscale app), press Use, then Start sending with "iPhone (Mac Audio Bridge)" as the source.
   - Expect the headline "Streaming to 100.64.0.10", the tag "in use", and "Path: Manual address, Tailscale, direct" (or "relayed").
   - Expect the packet rate to drop from about 400/s, because the WAN profile sends 20 ms frames.
   - Play something: the phone plays it over cellular.
3. Press "Back to receivers on the network". Streaming stops, or moves to the receiver picked under "Stream to" once that is visible.
4. **Without a typed address.** With the phone back on Wi-Fi, connect from the phone so its hello carries its tailnet addresses. Then turn Wi-Fi off on the phone.
   - After the liveness timeout, the path switches from "Wi-Fi (LAN)" to "Tailscale, …".
   - Back on Wi-Fi, it returns to "Wi-Fi (LAN)" once the receiver is seen again.
5. **Media.** Install Mac Audio Bridge, or set `AUDIO_SUITE_MEDIAREMOTE_ADAPTER`, so the adapter is found. Play music in Music or Spotify, and start sending to the phone.
   - The Media control card shows the title, artist, app and artwork.
   - The phone's player and lock screen show the same title and artwork.
   - Press play / pause, next and previous on the phone, and on its lock screen: the Mac's player follows, and the card updates within a second.
6. Turn "Phone controls this Mac's player" off. The sender restarts and the mute is kept. Play / pause on the phone now mutes and unmutes the Mac's stream instead, and Now Playing disappears.

## How to build and run
```sh
# From the repository root (debug build; the UI is embedded from apps/desktop/ui).
cargo run -p suite-desktop
# or build once and start the binary:
cargo build -p suite-desktop && target/debug/audio-suite
```

## Release build (signed, notarized DMG)
```sh
# NOTARY_PROFILE: a notarytool keychain profile (xcrun notarytool store-credentials).
# SIGN_IDENTITY: optional, SHA-1 of a "Developer ID Application" certificate
# (default: the first one in the login keychain). OUT_DIR: where the DMG goes.
NOTARY_PROFILE=<profile> OUT_DIR=<dir> scripts/release-macos-tray.sh   # --zip for a zip
```
The script builds the release binary (paths remapped, then stripped), bundles `Audio Suite.app` with `cargo tauri bundle` (the Tauri CLI is installed under the target directory if `cargo tauri` is missing), signs it with the hardened runtime and `apps/desktop/Entitlements.plist` (audio input only; no sandbox), notarizes and staples the app, packs `AudioSuite-<version>-macos-<arch>.dmg` with an Applications link, signs, notarizes and staples the DMG, and verifies. Without a usable `NOTARY_PROFILE` it signs only and says so. The Team ID is never stored in the repository.
It does not use `cargo tauri build` for the compile: that command makes cargo strip every artifact, which corrupts the proc-macro dylibs on current macOS (`mis-aligned LINKEDIT`).

Run on 2026-12-02: app and DMG notarized (Accepted) and stapled. `codesign --verify --deep --strict` passes; `spctl -a -vv` says "accepted, source=Notarized Developer ID" for the app and the DMG. `Info.plist` has `LSUIElement`, the three usage strings and `NSBonjourServices`. `strings` on the binary: 0 hits for `/Users/` and 0 for the user name.

### Install (for the person using it)
1. Open `AudioSuite-<version>-macos-arm64.dmg`.
2. Drag "Audio Suite" onto Applications (quit an older copy from the menu bar first, choose Replace).
3. Open it from Applications. The icon appears in the menu bar; there is no Dock icon.
4. Answer Allow when macOS asks: Local Network when the window first lists Macs or a stream starts, and System Audio Recording the first time a Mac's output is captured to send. A microphone prompt appears only if you pick a microphone as the source. A missed one can be changed in System Settings > Privacy & Security.

## Tray icon state
`suite_desktop_core::tray::TrayState` (Idle, Sending, Receiving, Both) is derived from whether the sender and the receiver run (`AppCore::activity`, which reads only those two flags: no discovery, device scan or rate bookkeeping), so the icon follows Start and Stop. In automatic mode (`m5-tray-follow-output`) the sender runs whenever the bridge driver is installed, so Sending means the sender is actually streaming, not just running. The shell polls it every 750 ms on its own thread, whether or not the window is open, and swaps between `icons/tray.png` and `icons/tray-active.png` (the same bars with a dot) only when the state changes. Both are template images, so macOS tints them. The tooltip names the state. The mapping has 3 unit tests; the swap itself was not watched live (no stream was started).
The app shows a menu-bar icon (five level bars) and no Dock icon. A left click opens the window. A right click opens the menu (Open, Stop Sending and Receiving, Quit).

## Live-test steps for the user
1. Stop the running `suite send` first, because both use the same source id and control port. Then start the app: `cargo run -p suite-desktop`.
2. Click the menu-bar icon. The window opens under it, and Receive → Macs fills within a few seconds.
3. Sender: Send → Send from "iPhone (Mac Audio Bridge)", then Start sending. Allow System Audio Recording when asked, and Local Network if asked. Play something to that output.
4. On the iPhone, open Mac Audio Bridge and pick this Mac, then press Connect, or pick the phone under "Stream to". Expect "Streaming to <phone>", a green dot, the phone listed, and about 400 packets/s.
5. Change Quality (Opus 128, then PCM), drag Volume, and press Mute. The phone should follow each change within a second, and its own controls should move the app's values.
6. Phone → Disconnect: the app shows "Sending as …" (paused). Pick the phone under "Stream to" again: streaming resumes.
7. Stop sending: the phone loses this Mac within a few seconds.
8. Receiver (needs another Mac that sends): Receive → pick that Mac → Play here. Expect "Playing <Mac>", the output device and a latency in ms. Change Latency to Low: the receiver restarts, and audio comes back within about 2 s. Stop sends `disconnect`.
9. Footer → Launch at login on: a LaunchAgent appears in `~/Library/LaunchAgents`. Turn it off again: the agent is removed.
10. Quit (footer, menu, or Cmd+Q in the menu): the menu-bar icon goes away, and the phone sees the Mac disappear.
