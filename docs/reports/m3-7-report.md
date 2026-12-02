# M3 step 3.7: media control and Now Playing (macOS sender)

> The Swift mac-audio-bridge code now lives in this repository under `apple/mac-audio-bridge`. mac-audio-bridge SHAs below refer to the standalone repository (mapping in [protocol.md](../protocol.md)).

Branch `m3-media-control`, stacked on `m3-macos-sender` (PR #6).

## Why

The phone decides what a playback command does (lock screen, Control
Center, AirPods, in-app buttons) with `MediaControlRouter.route`. It
controls the computer's player only when the active source reported
protocol version 2 or later **and** sent a `nowPlaying` value whose
`canControl` is true. Otherwise play / pause fall back to `setMuted` and
next / previous do nothing. The Rust sender reported version 5 but never
sent `nowPlaying`, so every play / pause from the phone became a mute.

## What was built

| Piece | Where | Swift counterpart |
|---|---|---|
| `MediaSystem` trait: start watching, `perform(command, is_playing)`, `can_control`, `stop` | `crates/bridge-engine/src/now_playing.rs` | `MacMediaControl` and `MediaCommandSender` (the system side) |
| `NowPlayingRelay`: a pure state machine. It builds `NowPlayingInfo`, throttles it with the M1 `NowPlayingThrottle`, sends to every phone that said hello on change, sends the current value to a phone right after its hello, flushes a deferred value, republishes when `canControl` changes, and passes `media` on (ignored before hello) | same | `MacMediaControl.republish` / `currentForNewPhone` / `perform`, `SenderController+Remote` `handle` / `broadcastNowPlaying` |
| `MediaLink`: what the control thread holds (system, event channel, relay) | same | the `media` property of `SenderController` |
| `fit_artwork(source, max_bytes)`: the **only** function that sizes artwork (600 px; JPEG quality 0.7, 0.5, 0.35 at each size, then the size ×3/4, down to 64 px, until the JPEG fits; a small upright JPEG within budget passes as is). `ArtworkSource` is the image backend (ImageIO, or a fake in tests) | same | `ArtworkThumbnail.jpeg` |
| `ArtworkCache`: makes the thumbnail again only when the adapter's artwork data changes | same | `NowPlayingMonitor.artwork(for:)` |
| `MacMediaSystem` | `crates/bridge-engine/src/now_playing_macos.rs` (macOS only) | `NowPlayingMonitor` and `MediaCommandSender` |
| `AdapterSnapshot::artwork_data` (strict base64, like `Data(base64Encoded:)`) | `crates/bridge-proto/src/media.rs` | `Data(base64Encoded:)` in the monitor |
| `SenderService::start_with_media(.., Option<Box<dyn MediaSystem>>)`. `start` still exists and passes `None` | `crates/bridge-engine/src/sender_service.rs` (about 30 added lines) | |
| `suite send` turns media control on by default on macOS. `--no-media-control` turns it off. If no media system can be made, it prints the reason and carries on | `apps/cli/src/send.rs`, `main.rs` | |

`sender_control.rs` got only comment changes. The media path runs beside
`SenderController`: `MediaLink::message` is called after
`SenderController::handle`, so the phone gets its `status` before
`nowPlaying`, in the same order as Swift.

### macOS integration (what works on macOS 15.4 and later)

- **Reading.** Since macOS 15.4, MediaRemote answers Now Playing queries only
  for entitled processes. Like the Swift sender, the Rust sender runs
  ungive/mediaremote-adapter (BSD-3-Clause). The entitled `/usr/bin/perl`
  loads `MediaRemoteAdapter.framework` and runs `stream --debounce=100`,
  which prints JSON lines. No permission is needed. If the child exits, it
  is restarted with the Swift backoff (1, 2, 5, 15, 60 s). A run longer than
  60 s resets the backoff, and so does a healthy line. After 5 failures in a
  row the sender reports `Unavailable`. Phones get `nowPlaying: null` while
  the child is down. The child is killed on stop.
- **Finding the adapter.** This repository does not build the adapter. It is
  looked for in this order:
  1. `$AUDIO_SUITE_MEDIAREMOTE_ADAPTER`
  2. the executable's folder, as a flat folder or an app bundle
     (`../Resources`, `../Frameworks`)
  3. `~/Applications/Mac Audio Bridge.app`
  4. `/Applications/Mac Audio Bridge.app`

  Each candidate can be a flat folder (`mediaremote-adapter.pl` plus
  `MediaRemoteAdapter.framework`) or an `.app` bundle.
- **Artwork.** A port of Swift `ArtworkThumbnail` (BridgeCore). ImageIO
  reads the size, type and EXIF orientation of the image. A JPEG with
  orientation 1, at most 600 px on its longest side and within the budget,
  is sent as is (a browser hands MediaRemote about 150 px). Otherwise the
  ladder keeps pixels before quality: it starts at the longest side capped
  at 600 px (600 px when the size is unknown; never upscaled), tries JPEG
  quality 0.7, 0.5 and 0.35 at that size, and only then shrinks to
  `max(64, p * 3 / 4)`: 600, 450, 337, 252, 189, 141, 105, 78, 64. The
  thumbnail applies the EXIF orientation and keeps the aspect ratio (a
  1280×720 source comes out at 600×338). `artwork_variants` makes two
  copies with `fit_artwork`: one within `NowPlayingInfo::LARGE_ARTWORK_BYTES`
  (40 KiB) and one within `NowPlayingInfo::MAX_ARTWORK_BYTES` (24 KiB). The
  second runs its own ladder from the top, and only when the first copy is
  too big. Each phone gets `NowPlayingInfo::outgoing` for its budget,
  `NowPlayingInfo::artwork_limit` of its hello. The large copy goes only to
  a v6 phone whose path is not expensive, as in Swift
  `MacMediaControl.outgoing`.
- **App name.** Launch Services looks up the bundle id and returns the app's
  file name without `.app` (for example "Music"). The result is cached per
  bundle id.
- **Commands.** The sender calls `MRMediaRemoteSendCommand` through
  dlopen / dlsym, with the same command ids as Swift (play 0, pause 1,
  toggle 2, next 4, previous 5). It runs on a dedicated thread, so the
  control thread never blocks. Sending still works for unentitled processes
  on current macOS. MediaRemote is tried on every command; when it reports failure,
  the adapter's `send <id>` serves that one command. A failure is not
  remembered, so `canControl` does not flip after one refused command.
- **`canControl`.** True when MediaRemote is usable or the adapter was found.
  When it changes, the relay republishes at once.
- **Other platforms.** `platform_media_system()` returns `Err` there and the
  sender runs without media control. This is a TODO: Windows GSMTC and Linux
  MPRIS. The non-macOS path is compiled by the Android target check.

## Parity with Swift, and differences

- Same wire messages, same throttle (0.5 s minimum interval, 2 s seek
  tolerance, a burst collapses to its last value) and same dedupe. The
  position moving forward on its own is never sent.
- Same `makeInfo` mapping. A duration of 0 or less is sent as absent. The
  elapsed time is extrapolated from the adapter's timestamp to the wall
  clock.
- Same hello behaviour: nothing before the first observation, otherwise the
  pending or last-sent value, including an explicit `null`.
- Commands: the same 5 `MediaCommand`s. The protocol has no seek or shuffle
  command (Swift has none either).
- **Difference:** the fallback when `MRMediaRemoteSendCommand` fails is the
  adapter's `send`, not media-key events. Media keys need AppKit and the
  Accessibility permission for the terminal. The adapter path needs neither.
  Because of this the sender never reports `canControl: false` for a missing
  permission, as long as the adapter or MediaRemote exists.
- **Difference:** the app name is the bundle's file name. Swift prefers the
  running app's `localizedName`. The two match for normal apps.
- **Difference:** the sender has no menu UI, so it does not show the reason
  Now Playing is unavailable. `NowPlayingRelay::problem()` holds it for a
  future tray app (M5).

## Gaps

1. The adapter is not built here. On a Mac without Mac Audio Bridge
   installed, set `AUDIO_SUITE_MEDIAREMOTE_ADAPTER` to a built copy
   (`ThirdParty/mediaremote-adapter` in mac-audio-bridge, v0.7.7).
   Otherwise only commands work, and Now Playing stays `null`, so the phone
   still mutes. Vendoring the adapter and building or bundling it belongs
   with the M5 tray app bundle.
2. No Swift golden for the adapter-line parser or for throttle traces. The
   wire messages (`nowPlaying-null/full/minimal`, `media-*`) are already in
   the golden catalog and pass both directions. The parser and throttle are
   the M1 ports and are tested with the cases ported from
   `MediaControlTests.swift`.
3. Windows and Linux have no media system yet.

## Tests

- `bridge-engine` unit tests, `now_playing` (20): `fit_artwork` with a fake
  `ArtworkSource` (every quality before the size shrinks by a quarter; the
  larger size at a lower quality wins over a smaller size at a higher one;
  the exact Swift size / quality order for 1280, 600, unknown, 300, 150 and
  40 px sources, written out by hand; no upscaling; a JPEG within size and
  budget passed as is, one over either re-encoded; a zero budget or a
  backend failure gives nothing), `artwork_variants` (one encode when the
  large copy fits the compact budget, a second ladder from the top when it
  does not, a large JPEG passed through with a re-encoded compact copy),
  each phone getting the artwork its hello allows (v6 on
  an inexpensive path: large; v6 on an expensive path, v5, no version:
  compact), the artwork cache, `make_info`, sending on change to every
  phone with dedupe, a burst being deferred and flushed, the value on
  hello, `Unavailable` sending `null`, republishing when `canControl`
  changes, `media` needing a hello and carrying the play state, and
  `MediaLink` end to end with a fake system.
- `now_playing_macos` (14, plus 1 `#[ignore]`d live check): adapter
  discovery (flat folder, `.app`, `Contents/MacOS`, incomplete folders),
  command ids, the adapter reader (merge, diff, garbage, empty), a real
  ImageIO thumbnail of a 600×600 noise BMP (a JPEG within budget),
  undecodable artwork, and the Swift `ArtworkTests` ported against real
  ImageIO: a 16:9 source at 600×338 within 40 KiB with a compact copy of at
  least 337 px within 24 KiB, quality dropping before pixels, pixels
  shrinking to 450 px once no quality fits at 600, a small JPEG sent as is,
  a small PNG re-encoded as a JPEG at its own 300 px, a large square source
  capped at 600 px, and a budget nothing meets. The ignored test reads the real Now Playing state
  through the installed adapter and sends no command. It passed here with a
  real player: app name found, thumbnails of 6 KB and 24 KB (within the
  24 KiB budget), and `MRMediaRemoteSendCommand` resolved, so live commands
  take the MediaRemote path.
- `MediaLink` starts with the system's `canControl` (Swift seeds `method`
  in `init`). Before that fix, the first control pass could take the
  initial `false → true` for a change, send `null`, and defer the first
  real value. The loopback test, which waits 100 ms before the first
  observation, failed every time without the fix.
- `tests/sender_media.rs` (1): the real `SenderService` over loopback TCP
  with a fake `MediaSystem`. It checks that `status` comes before
  `nowPlaying` on hello, that a repeated observation is deduped, that a
  change is sent, and that the phone's toggle and next reach the system
  with the play state. The sender's mute is untouched.
- CLI: `--no-media-control` parses, and media control is on by default.

Gates:

- `cargo test --workspace`: 637 passed, 0 failed, 1 ignored (after the
  600 px artwork ladder).
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `scripts/compat-check.sh`: OK. The fixture regenerated unchanged.
- `scripts/check-targets.sh`: all OK.

## Live test (for the user)

Before you start, make sure the Mac Audio Bridge app is in `~/Applications`
or `/Applications` (it carries the adapter), or set
`AUDIO_SUITE_MEDIAREMOTE_ADAPTER`. The sender prints
a `media control: …` line only on macOS and only when something is missing. Note that
`cargo build --release` in a shared target folder replaces the binary of a
sender that is still running, so stop the old sender first.

1. Build and restart the sender: `cargo build --release -p suite-cli`, then
   `suite send --device "<capture device>" --log-dir <dir>`.
2. Start music in any Mac player. Connect from the phone (Receiver 0.7.0).
   The Receiver should show the track title, artist and **artwork** for
   this source, and the lock screen should show the Mac's track rather
   than the source name.
3. **Lock-screen play / pause:** pause on the lock screen. The Mac player
   should pause, the phone's status should **not** turn muted, and the
   lock screen should show the paused state within about 1 s. Press play,
   and the Mac should resume.
4. **AirPods double-tap** (or a single press, depending on the AirPods
   settings): next track on the Mac, and the new title and artwork on the
   phone within about 1 s.
5. **Next / previous** from Control Center: the Mac player follows.
6. Quit the Mac player. The phone's Now Playing should clear, and play /
   pause should go back to mute / unmute (the Swift behaviour when nothing
   plays).
7. `sender-events.jsonl` logs each `media` command with its value.
