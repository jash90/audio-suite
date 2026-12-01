# M8.1 report: peer handoff (`peer-link`)

Branch `m8-peer-link` from `main` at `3d67947` (local, not pushed). Clean-room:
sources and rules in [../clean-room.md](../clean-room.md), section M8. Spec:
[../m8-spec.md](../m8-spec.md). macOS first; Windows and Linux are paused.

Status: **protocol, pairing, state machine, macOS adapters and CLI done and
unit-tested with fakes; nothing was run against real devices or the real
keychain; the live test needs the user and a second Mac.**

## Gates (on `36fe4ab` plus this report-only commit, clean tree)
- `cargo test --workspace`: 401 passed, 0 failed (313 at `3d67947`)
  - `peer-link`: 78 tests (handoff 24, connection 16, pairing 8, session 7, messages 4, devices 6, keychain adapter 2, IOBluetooth adapter 4, store 2, frame 2, discovery 2, peer id 1)
  - `suite-cli`: 10 new (`suite peer` argument parsing 2; over 127.0.0.1 with fakes 8: pairing + pull, push, dry run, rollback with the HID fallback text, multipoint pull, pull of a device that is only here, wrong code, an unpaired computer)
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/check-targets.sh`: OK. `peer-link` (core, no features) is now checked on all five targets, and `peer-link --features macos` on `aarch64-apple-darwin`. All 10 steps pass, including `bridge-opus` for iOS and the Android test build (which now includes `peer-link`); only cpal (ALSA) for Linux is skipped (not a Linux host).

## What works (unit-tested)
- **Docs first**: `docs/m8-spec.md` (behaviour for both device kinds, protocol, security, state machine, failures, live plan), `docs/clean-room.md` (M8 section), `docs/architecture.md` (`peer-link` and M8 rows).
- **Protocol** (`crates/peer-link`): own `peer-link` v1 on the `bridge-proto` frame codec; plain and sealed records; hand-written binary messages; version negotiation by min/max ranges.
- **Pairing**: 6-digit one-time code (uniform, single use, 120 s), SPAKE2 (RustCrypto `spake2` 0.4, Ed25519) with both peer ids as identities, HKDF-SHA256 (RFC 5869) over a transcript of both `Hello`s and SPAKE2 messages, HMAC key confirmation checked in constant time.
- **Sessions**: per-session keys from the pairing key and both fresh nonces, one ChaCha20-Poly1305 key and IV per direction, sequence-number nonces, strict ordering.
- **Adversarial cases covered**: wrong code (both sides fail, nothing stored, the right code afterwards is refused because the code is spent), expired code, no pairing window, tampered `Hello` during pairing, impostor with a known id but no key, unexpected responder, unknown peer, in-session replay, replay of an old session's records (single record and a whole recorded handshake), reflection, tampering of every byte, version ranges that do not overlap, garbage records, a peer that claims our own id.
- **Handoff state machine** (virtual clock): pull and push; release → `Released` → take over; refusal when the device is not on the releaser; release failure; take-over failure with rollback; failed rollback as its own terminal state; timeouts at every wait (releaser's disconnect hangs, `Released` never arrives, taker's connect hangs past its budget, `Taken` never arrives); late connect after a timeout is undone; link loss before and after the release; user cancel; both sides claiming the same device in all four `TakeRequest`/`GiveOffer` combinations, from both orders (the lower peer id wins on both sides). Two mutations (inverted tie-break, no undo of a late connect) were each caught by the tests.
- **macOS adapters behind traits** (feature `macos`): keychain store (`security-framework`; generic password items, service `audio-suite.peer-link`) and IOBluetooth device control (`objc2-io-bluetooth`: `deviceWithAddressString`, `pairedDevices`, `isPaired`, `isConnected`, `openConnection`, `closeConnection`, `deviceClassMajor`). Each is split into a thin system binding and logic tested against fakes; tests and gates never call the system bindings.
- **CLI**: `suite peer pair` (shows a code and advertises `_audiosuite-peer._tcp` with `pair=1`) / `suite peer pair --code N`, `suite peer list [--devices]`, `suite peer handoff <device> [--give] [--dry-run]`, and `suite peer listen [--dry-run]`. `listen` was not in the requested command list but is needed: the other Mac must serve requests. `--dry-run` wraps the device control so it can only read (it still refuses what the real call would refuse: not connected, not paired, unknown); `handoff --dry-run` opens an authenticated session, asks the peer for the device's state, prints the plan and sends no handoff message. Other platforms get a "macOS-only in M8.1" error. A pull of a device that is already connected here still asks the peer to release it (multipoint headphones: the release is what moves the audio); a `not holder` answer then reports "already connected here".

## What public API cannot do (and the fallbacks)
From the IOBluetooth headers (read in the objc2 bindings):
- `openConnection`/`closeConnection` promise a **baseband** link only. Whether macOS then brings A2DP/HFP or HID up by itself, and whether the device stays away from the releaser, is unverified (live items L3, L4, L6).
- **No unpairing, no link-key access, no profile selection** in the public headers. So when an Apple Magic peripheral keeps a bond to one host only (open question, L5), the take-over on the other Mac cannot be made to work in software: the CLI rolls back to the releaser and prints the documented manual path (switch the peripheral off and on and pair in System Settings, or pair it with its cable). Writing link keys into the system Bluetooth configuration would need root and undocumented files; it is out of scope.
- `IOBluetoothDevicePair` exists for the guided re-pair; M8.2 wires it if L5 shows it is needed.
- HID peripherals may reconnect to their last host on a key press (`HIDReconnectInitiate`), racing the taker; the taker pages at once after `Released`.

Other known limits: no forward secrecy (a stolen pairing key decrypts recorded sessions of that pair); the `spake2` crate is not independently audited and does not claim RFC 9382 conformance; a stray client that speaks the protocol can spend a shown code; a releaser whose `Taken` is lost reclaims and may meet a multipoint device that is now on both Macs.

## Live-test plan (needs the user and a second Mac)
A **second Mac is required**. One Mac cannot pair with itself: both processes share the keychain identity and the protocol refuses a peer with its own id. The loopback path is covered by the CLI tests. For HID, keep a spare input device on both Macs. The steps are L1–L9 in `docs/m8-spec.md` section 8; in short:
1. Both Macs: `suite peer listen --dry-run`, and only `handoff --dry-run` against it (a dry-run listener answers as if it released). Restart both listeners without `--dry-run` before step 2's real moves. On A: `suite peer pair`; on B: `suite peer pair --code …` (try one wrong code first, then a fresh code). `suite peer list` on both.
2. B: `suite peer handoff <headphones> --dry-run`, then for real, pull and `--give`; measure time to audio. Watch whether the headphones page A again (L3) and whether audio comes up without user action (L4).
3. Magic Keyboard paired to both Macs: direct reconnect (L5), then handoff both ways with key presses during the switch (L6); same for trackpad and mouse.
4. Pull A's network after `Released` (L7: A rolls back within 20 s); both Macs hand off the same device at once (L8: one Conflict).
5. L9: IOBluetooth calls run on a CLI worker thread without a run loop; confirm they take effect.

## Merging with other branches
`git merge-tree --write-tree --name-only m8-peer-link m7a-dsp` (read-only) reports three conflicts, all mechanical:
- `docs/clean-room.md`: add/add (`m7a-dsp` creates the file with a crate-specific title). Resolution: keep one file, a generic title, and the M7a and M8 records as separate `##` sections (this branch already uses that layout).
- `Cargo.toml`: both add a workspace member (and this branch adds `[workspace.dependencies]`). Resolution: keep both members and the dependency table.
- `docs/architecture.md`: both edit crate and milestone rows. Resolution: take each branch's own rows.

## Commits
`43eb92c` docs, `4d04f4c` core, `9bdefeb` macOS adapters, `5ee5193` CLI, `ccfc9ad` report, `36fe4ab` review fixes, plus this report update.
