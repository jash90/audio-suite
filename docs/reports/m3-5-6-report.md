# M3.5 / M3.6 report: source arbitration and Internet mode in the Rust sender

Branch `m3-arbiter-wan`, stacked on `m3-macos-sender` (PR #6, not merged). Local only, not pushed.
Status: **built and tested on loopback; the live tests below are open.**

## Gates (`CARGO_TARGET_DIR=~/Projects/audio-suite-wt/m3-macos-sender/.target-m3`)
- `cargo test --workspace`: 586 passed, 0 failed. 28 of them are new: 19 unit tests and 9 integration tests.
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings.
- `scripts/compat-check.sh`: OK. The regenerated Swift fixtures were byte-identical to the committed ones.
- `scripts/check-targets.sh`: OK. As before, it skips cpal (ALSA) for Linux on this Mac.

## What was built

### 3.5: arbitration between senders and phones
`bridge_proto::arbiter::SourceArbiter` belongs to the phone. The Swift Mac sender never runs it: it carries out
`connect` / `release`, reports `usedBy`, and sends `claim` after an explicit action on the Mac. The Rust sender now
does the same.
- `sender_takeover` (new module):
  - `PendingClaim` (Swift `pendingClaimSince`): 10 s lifetime. The claim is sent before the status that reports
    streaming, to every session of the streamed receiver. A phone's `connect` or `release` drops it.
  - `streams_to` (Swift `isStreaming(to:)`): matches the receiver service, or a chosen host that is one of the
    phone's tailnet addresses.
- `SenderController` additions:
  - `resume_after_release()` (Swift "Resume streaming"): the only thing that claims.
  - `choose_host()`, `forget_remote_receiver()`, `is_released()` and `used_by()`.
  - The release guard gained Swift's `|| isStreaming(to:)` arm.
- `SenderService::resume_after_release()` makes it available to a tray. `SenderStatus` carries `released` and
  `used_by`, and the CLI line shows "nobody (used by X)".
- Starting the sender never claims a phone. This matches Swift `OutputRestoreModel`, where the first observation
  is not a transition. A sender that auto-picks the only visible receiver while the phone plays another computer
  is released by the phone once.

### 3.6: Internet mode
- `sender_internet` (new module): `InternetMode` holds:
  - the tailnet book (from each hello; tailnet addresses only, IPv4 first, moved on a receiver rename). It feeds
    `ReceiverSelection` remote reachability, so a phone that Bonjour cannot see stays a valid target.
  - the expensive-path flag per receiver.
  - the Tailscale state and status, and this computer's own tailnet addresses (reported in `tailnetAddresses`).

  `decide_link` is Swift `updateProfile`. The profile comes from the address actually streamed to: WAN for a tailnet
  or public address, a host name, or a phone on an expensive path (keepalive flag or hello). It is always LAN when
  not streaming. The path is `StreamPath::classify` with Tailscale's direct/relay information.
- `receiver_path` (new module): `ReceiverPath` is now the only owner of the UDP target. It keeps one
  `PathFailover` per logical target:
  - **Local** is chosen by a local-only `ReceiverEndpoint`, unchanged from PR #6: LAN before other, the session
    address first within a kind, sticky until Reconnect.
  - **Remote** is the phone's tailnet address: the hello's addresses, plus the addresses of control sessions that
    came over the tailnet (remembered for the target, so the path does not vanish while that session is down), on
    the browsed receiver port (default 49000).
  - **Reconnect** calls `path_failed`. If the path is still Local, the next local address is tried.
  - **Keepalives** call `path_alive` (1 Hz). A LAN control session of that phone counts as local evidence.

  Local counts as available while the browse lists the receiver with a usable address or a LAN session is open,
  held for 30 s. A control session that reconnects is therefore not fresh evidence, which prevents flapping.
- `tailscale_monitor` (new module):
  - The `TailscaleProbe` trait. `CliTailscaleProbe` runs `tailscale status --json` from the usual macOS, Linux or
    Windows paths and kills it after 5 s; it is read-only.
  - `TailscaleMonitor` runs it on its own thread: at start, every 30 s while idle, and every 10 s plus at once
    while streaming.
  - Tests use fakes or stand-in scripts and never run the real CLI.
- Wiring in `sender_service` and `send.rs`:
  - encoding = `profile.encoding(lan pick, internet quality)`; `SenderSettings.profile` follows the link.
  - The liveness timeout follows the profile: 3 s on LAN, 5 s on WAN.
  - The data meter uses the real path.
  - The status gains `path`, `profile`, `qualityNote` and `tailnetAddresses`.
  - The stats line gains `path` and `profile`, and the CLI line shows "via Tailscale direct (wan)".
  - `suite send` turns the CLI probe on.

## Swift parity
- Same as Swift:
  - connect, release by name and `usedBy`; the release guard; claim ordering and lifetime.
  - status de-duplication and heartbeat, unchanged.
  - the WAN encoding (20 ms Opus at the rung, 24 kbit/s copies); `setInternetQuality` stored and applied on WAN.
  - quality notes, checked against the Swift golden `profiles[].qualityNotes`.
  - the profile decision; the failover rules (the existing `PathFailover` port).
- Deliberate differences, because a desktop sender has no virtual output device:
  - A release always pauses (Swift restores the previous output when it can).
  - The only Mac-side takeover action is `resume_after_release`.
  - "Local available" also counts a LAN control session, because mdns-sd misses receivers. It is held 30 s against
    flapping.
  - A control session that came over the tailnet is used as a remote candidate even when the hello did not list it.
    This keeps PR #6 behaviour.
- Change from PR #6: when a tailnet address is known and the LAN address times out, the audio moves to the tailnet
  before any other LAN address is tried. It returns to the LAN only on fresh evidence, at least 10 s later.
  `ReceiverEndpoint::new()` (which includes tailnet addresses) is no longer used at runtime; the runner uses a
  local-only endpoint inside `ReceiverPath`.

## Gaps
- The tailnet book is not persisted across runs (a phone's next hello refills it).
- Own tailnet addresses come only from the Tailscale CLI. Swift reads the network interfaces first.
- Host targets: IP literals only (no DNS on the control thread). Nothing in the CLI chooses a host yet; the API is
  there for a tray.
- The CLI has no "resume" command; `SenderService::resume_after_release` is API only.
- The status `quality` still reports the LAN pick on WAN, as Swift does; the note carries the WAN rung.
- On loopback, WAN can only be driven by the expensive flag. A real tailnet path, direct versus relay, and Wi-Fi
  failover need the live tests.

## Tests
- Unit tests:
  - `receiver_path` (10): LAN preferred and tailnet after a timeout; the LAN comes back only after the backoff; a
    dead LAN that keeps looking alive returns at most 8 times in 10 minutes, with gaps that grow to minutes; the
    receiver reappearing after the hold brings the LAN back at once; with both paths dead, every timeout tries the
    other path; a phone on the tailnet only; a tailnet session address survives that session closing; the PR #6 alternating-session replay; a link-local scope; host targets.
  - `sender_internet` (3), `sender_takeover` (3).
  - `tailscale_monitor` (3): poll timing; CLI missing, running, stopped, and hung then killed.
- `tests/sender_arbitration.rs` (5), with real `SenderController`s and the real phone `SourceArbiter`:
  - two senders take one phone over from each other: connect, connect, resume and claim, disconnect.
  - a sender that starts on its own is released once and never claims.
  - two phones on one sender: the newest connect wins.
  - WAN encoding, status and `setInternetQuality` against the golden fixture.
  - own tailnet addresses reach every phone, and a tailnet host target counts as that phone.
- `tests/sender_internet_loopback.rs` (4), with real services, the M2 receiver and TCP:
  - expensive keepalives give WAN with 20 ms datagrams, the Saver rung, and LAN again with no reconnect.
  - an expensive hello alone selects WAN.
  - two senders compete over real connections, with the receiver gate following the arbiter.
  - failover and recovery through the service's liveness check: the receiver goes away, the sender reconnects; a
    receiver back on the same port gets audio and keepalives, with no further reconnects.

## Live tests for the user
Run `suite send --log-dir <dir>` with the usual options. Watch the 5 s CLI line, plus `sender-events.jsonl`
(`target`, `reconnect`, `resume`) and `sender-stats.jsonl` (`path`, `profile`, `link`, `reconnects`).

1. **Two phones.** Use both phones on the same Wi-Fi with the iOS receiver app, and one `suite send`.
   1. On phone 1, tap the computer. Audio plays on phone 1.
   2. On phone 2, tap the same computer. Audio moves to phone 2 within about 1 s. Phone 1 shows it stopped, with
      no "used by". The CLI shows "to: <phone 2 receiver>".
   3. On phone 1, tap Disconnect. Phone 2 keeps playing.
   4. On phone 2, tap Disconnect. The CLI shows "nobody (released)".
   5. Optional, with the Mac app running too: tap the Mac on phone 2. `suite send` shows "nobody (used by <Mac>)".
2. **Phone on cellular through Tailscale.** Tailscale must run on the computer and the phone.
   Cost warning: while `suite send` runs, a phone that leaves the LAN keeps receiving over cellular, about 87 MB/h
   at Standard. The sender also streams silence, so data is used even when nothing plays. Disconnect on the phone
   or stop `suite send` when you are done.
   1. Start on Wi-Fi and let the phone connect once, so it learns this computer's tailnet address from the status.
      Check that `tailscale status` lists the phone.
   2. Turn Wi-Fi off on the phone. Within about 3–5 s `sender-events.jsonl` logs a `reconnect` to a 100.x address,
      and the CLI shows "via Tailscale direct (wan)" or "relay (wan)".
   3. Check that audio continues after a short gap and `profile` is `wan` in the stats.
   4. Change the Internet quality on the phone to Saver. `mb_per_hour` in the stats drops to about 72 (direct).
3. **Wi-Fi off/on failover.**
   1. Continue from step 2 and turn the phone's Wi-Fi back on. Within about 10 s after the phone's control session
      returns over the LAN (or at once if Bonjour had dropped the receiver for more than 30 s), the events log a
      `target` with the LAN address, and the CLI shows "via Wi-Fi (lan)".
   2. Toggle Wi-Fi off and on a few times, 20 s apart. Each change moves the audio once. With the LAN unusable,
      the returns to it back off: 10, 20, 40 s and so on. They must not alternate every few seconds.
