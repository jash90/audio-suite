# M8 spec: peer handoff (`peer-link`)

Status: M8.1 (protocol, pairing, state machine, macOS adapters, CLI) and
M8.2 (long-lived node with reconnecting sessions, the tray app's "Devices"
tab; sections 6.1, 6.2 and 9). Protocol version 2 adds the phone handoff
([phone-handoff.md](phone-handoff.md), section 5). macOS first; Windows and Linux are paused. Clean-room: every source is listed in
[clean-room.md](clean-room.md), sections M8 and "Phone handoff".

Tags follow [architecture.md](architecture.md): **[Certain]** read or run
during M8.1, **[Likely]** general knowledge not re-checked, **[Guessing]** an
estimate. **[Derived]** marks a design choice worked out here.

## 1. What the user gets

Two or more of the user's Macs run `suite peer listen`. Each Mac is paired
with the others once, with a one-time code. After that, on the Mac where the
user sits:

```
suite peer handoff "Magic Keyboard"        # bring the keyboard here
suite peer handoff 04:52:c7:aa:bb:cc --give --peer Studio   # send it there
suite peer handoff "WH-1000XM5" --dry-run  # check everything, change nothing
```

"Handoff" moves one Bluetooth device from the Mac that has it (the
**releaser**) to the other Mac (the **taker**). The sequence is always:

1. the releaser **releases** the device,
2. the releaser **acknowledges** the release to the taker,
3. the taker **takes over** the device,

with a timeout on every step and a rollback (the releaser reconnects) when
the taker cannot finish.

Without `--give` the command runs on the taker and pulls the device here
(the common case: "I sit down at this Mac, give me my keyboard"). With
`--give` it runs on the releaser and pushes the device to `--peer`.

There is no wire compatibility with any existing switching tool. The
protocol is our own, named `peer-link`.

## 2. Device kinds: what release and take-over mean

Both kinds are Bluetooth Classic (BR/EDR) devices addressed by their 48-bit
device address (`BD_ADDR`, shown as `aa:bb:cc:dd:ee:ff`). The kind comes
from the major device class in the Class of Device field (Bluetooth
Assigned Numbers, "Baseband"): major class `0x04` Audio/Video is
**audio**, `0x05` Peripheral is **HID**. [Likely, assigned numbers not
re-opened] Any other class is handled as *other* (same calls, no HID
fallback text).

### 2.1 What public IOBluetooth offers [Certain]

From the `IOBluetoothDevice` and `IOBluetoothDevicePair` headers (read in
the `objc2-io-bluetooth` 0.3.2 bindings, which mirror Apple's public
headers and doc comments):

| Call | What the header promises |
|---|---|
| `+deviceWithAddressString:` | the device object for `xx:xx:xx:xx:xx:xx` |
| `+pairedDevices`, `-isPaired` | paired devices of the system; whether a device is paired |
| `-isConnected` | "whether a **baseband** connection to the device exists" |
| `-openConnection` | "Create a **baseband** connection"; synchronous, default page timeout, no authentication required; since 10.7 "Connection Exists" is reported as an error |
| `-closeConnection` | "Close down the **baseband** connection"; synchronous |
| `-deviceClassMajor`, `-name`, `-addressString` | class, name, address |
| `IOBluetoothDevicePair` (`+pairWithDevice:`, `-start`) | starts pairing with a device that is reachable for pairing |

What is **not** in the public headers: removing (unpairing) a device,
reading or writing link keys, or forcing a specific profile (A2DP, HFP,
HID) to come up. A grep for `remove`/`unpair` in the bindings finds only
`removeFromFavorites`. [Certain]

The calls promise a *baseband* (ACL) link, nothing more. Whether macOS then
brings up the audio or HID profile on its own, and whether the device
stays away from the releaser, are the first things the live test must
answer (section 8). [Likely that the system does bring the profiles up,
because pairing in System Settings uses the same stack; not verified]

### 2.2 Bluetooth headphones

Premise from the user: both Macs are already paired with the headphones.

- **Release on A**: `closeConnection` on the device's baseband link. All
  profiles on top of it (A2DP, AVRCP, HFP) go down with it. [Likely]
- **Take over on B**: `openConnection` (B pages the device). The device
  accepts because it holds a link key for B. macOS then connects the audio
  profiles. [Likely]
- **Multipoint headphones** can hold links to two hosts at once. Then B may
  already be connected; take-over is then a no-op success, and the release
  on A is what moves the audio. [Derived]
- **Risk**: many headphones reconnect to the *last* host on their own after
  a disconnect, or on power-up. A releases, then the headphones page A
  again before B pages them. Mitigation: the taker pages immediately after
  the acknowledgement, and the releaser does not try to reconnect during the
  handoff. [Guessing how often this happens; live-test item L3]

### 2.3 Apple HID peripherals (Magic Keyboard, Trackpad, Mouse)

- **Release on A**: `closeConnection`. The Bluetooth HID Profile lets a
  device declare `HIDReconnectInitiate` (the device re-pages its host after
  a link loss) and `HIDVirtualCable` (the device is bound to one host at a
  time). [Likely, HID Profile 1.1 SDP attributes, not re-opened] With
  `HIDReconnectInitiate`, a key press after the release may reconnect the
  device to A. The taker must page at once.
- **Take over on B**: `openConnection`. This works only if the peripheral
  still holds a valid link key for B.
- **Open question, not a premise**: whether an Apple Magic peripheral keeps
  bonds to more than one host at a time. If it keeps only the latest,
  connecting on B after A paired it (or the other way) fails with an
  authentication or page error. No public API can fix that:
  - link keys cannot be read on A or written on B with public API;
  - a device cannot be unpaired with public API;
  - `IOBluetoothDevicePair` needs the device to be reachable for pairing,
    which is the peripheral's own decision (power cycle or cable).
  [Certain that the APIs are absent; Guessing about the peripheral's bond
  storage — live-test item L5]

Fallbacks, in order:

1. **Direct reconnect** (`openConnection` on B). Works if the peripheral
   holds bonds for both Macs. Always tried first.
2. **Guided re-pair** on B: the CLI tells the user to switch the peripheral
   off and on (Apple's troubleshooting article suggests this when a Magic
   accessory will not connect), then runs `IOBluetoothDevicePair`. If that
   fails, it asks for the cable: Apple documents pairing a Magic accessory
   by connecting it to the Mac with the cable and switching it on
   (support.apple.com/102498; Mac User Guide, "Connect accessories").
   [Certain, both pages fetched; Guessing that a re-pair on B invalidates
   the bond on A, so the next handoff back needs the same step]
3. **Report and stop**: when neither works, the handoff ends as
   `TakeFailed`, the releaser rolls back, and the user keeps the device on A.

M8.1 implements fallback 1 and reports fallback 2 as an instruction (the
re-pair call itself is M8.2, once L5 says whether it is needed). Writing
link keys into the system Bluetooth configuration (root, undocumented
files) is out of scope: private, fragile, and against the project rule of
public API first.

### 2.4 Bluetooth permission

A process that uses IOBluetooth on recent macOS needs the user's Bluetooth
permission; a CLI inherits it from the terminal app. [Likely] Tests and
gate runs never call the real adapter.

## 3. Discovery

- Service type `_audiosuite-peer._tcp`. The service name `audiosuite-peer`
  is 15 characters, the maximum RFC 6335 allows. [Certain, counted]
- Instance name: the Mac's host name. TXT keys:
  - `v`: highest protocol version this build speaks (`2` since the phone
    handoff, `1` before);
  - `id`: the peer id, 32 hex digits;
  - `pair=1` only while a pairing window is open.
- Advertising and browsing reuse the `discovery` crate (`Discovery` trait;
  on macOS the `mdns` backend registers with the system Bonjour daemon).
- Discovery is a hint only. Identity is proven by the session handshake,
  never by the TXT record.

## 4. Wire format

### 4.1 Frames

TCP, one connection per session. Every frame uses the existing
`bridge-proto` framing (`encode_frame`, `ControlFrameDecoder`): a big-endian
`u32` length (1..=65536) and the payload. [Certain, the codec does not look
inside the payload] Two quirks carry over and are acceptable here: a bad
length is fatal for the connection, and frames completed earlier in the same
read are dropped with it. `peer-link` itself refuses payloads above 16 KiB.

### 4.2 Records

The first payload byte is the record type:

| Byte | Record | Rest |
|---|---|---|
| `0x01` | plain | one handshake message |
| `0x02` | sealed | `seq: u64 BE`, then ChaCha20-Poly1305 ciphertext + 16-byte tag |

Sealed records:

- AEAD: ChaCha20-Poly1305 (RFC 8439).
- Nonce: the 12-byte direction IV XOR (`0u32 BE` ‖ `seq BE`), the
  construction of TLS 1.3 (RFC 8446, section 5.3). [Certain, standard;
  Derived to use it here]
- AAD: `"peer-link"` ‖ negotiated version ‖ `0x02` ‖ `seq`.
- `seq` starts at 0 in each direction and must be exactly the next
  expected value. TCP keeps order, so any gap, repeat or reordering is an
  attack or a bug, and the session closes.
- At `seq = 2^64 - 1` the session closes; a new one starts with new keys.

### 4.3 Encoding

Hand-written binary: a message is one type byte and fixed fields;
integers big-endian; strings are `u16` length + UTF-8 (at most 255 bytes
for names); trailing bytes are an error. No serde, so decoding is
deterministic and cheap to fuzz later.

### 4.4 Messages (version 1)

Plain (before keys exist):

| Code | Message | Fields |
|---|---|---|
| `0x01` | `Hello` | `min_version u8`, `max_version u8`, `purpose u8` (1 pair, 2 session), `peer_id [16]`, `nonce [32]` |
| `0x02` | `PairMessage` | `spake [33]` |
| `0x03` | `PairConfirm` | `mac [32]` |
| `0x04` | `Abort` | `reason u8` (unauthenticated: logged, never trusted) |

Sealed (after keys exist):

| Code | Message | Fields | Sent by |
|---|---|---|---|
| `0x10` | `PeerInfo` | `name str` | both, first sealed record (key confirmation) |
| `0x11`/`0x12` | `Ping`/`Pong` | `token u64` | either |
| `0x20` | `DeviceQuery` | `address [6]` | either (used by `--dry-run`) |
| `0x21` | `DeviceState` | `address [6]`, `paired u8`, `connected u8` | answer |
| `0x30` | `TakeRequest` | `handoff_id [16]`, `address [6]`, `kind u8` | taker: "release this to me" |
| `0x31` | `GiveOffer` | `handoff_id`, `address`, `kind` | releaser: "I will release this to you" |
| `0x32` | `Ready` | `handoff_id` | taker, answer to `GiveOffer` |
| `0x33` | `Released` | `handoff_id` | releaser: the acknowledgement |
| `0x34` | `Refused` | `handoff_id`, `reason u8` | either, instead of going on |
| `0x35` | `Taken` | `handoff_id` | taker: done |
| `0x36` | `TakeFailed` | `handoff_id`, `reason u8` | taker: releaser must roll back |
| `0x37` | `Cancel` | `handoff_id`, `reason u8` | either |
| `0x7f` | `Bye` | | either |

Reasons: 1 not holder, 2 busy, 3 device error, 4 timeout, 5 conflict,
6 not paired, 7 cancelled by user, 8 version mismatch, 9 bad code,
10 not pairing, 11 protocol error, 12 unknown device (version 2 only).

Version 2 adds `0x40` to `0x47`: the device list, release and take-back of
the phone handoff, and the device-location exchange by opaque id
([phone-handoff.md](phone-handoff.md), section 5.3).

### 4.5 Versioning

The connecting side (**initiator**) sends `Hello` first; the listening side
(**responder**) answers with its own `Hello`. The version is
`min(max_i, max_r)`; it must be at least `max(min_i, min_r)`, otherwise the
responder answers `Abort(version mismatch)` and closes. The message set is
fixed per version: an unknown code is a protocol error. A later version
adds codes and raises `max_version`; it keeps version 1 while any paired
peer still advertises `v=1`. [Derived]

Version 2 (the phone handoff) is the first such addition: this build
speaks 1 and 2, and a connection refuses a version 2 message in both
directions of a version 1 session, so an old peer never receives a code it
does not know. Its codes are `0x40` to `0x47`.

Over a version 2 session a Mac-to-Mac handoff starts with a by-id
question: the initiator sends `DeviceWhere` for the device and sends the
address-bearing `TakeRequest` or `GiveOffer` only once the responder said
(`DeviceThere`) that it has the device: paired for a push, connected for a
pull. A peer without devices, a phone, is refused (`not paired`, `not
holder`) and never receives the address. A responder that does not answer
within 5 s is refused `timed out`. Over version 1 the messages go out as
before. [Derived]

## 5. Security

### 5.1 Pairing with a one-time code

Construction: SPAKE2 (Abdalla and Pointcheval, 2005; RFC 9382 describes the
same protocol), through the RustCrypto `spake2` crate 0.4 on the Ed25519
group. [Certain, crate source read] The crate states it is compatible with
its author's Python implementation; it does **not** claim to implement
RFC 9382's exact transcript, and it carries a "never independently audited"
warning. Interoperability with other SPAKE2 implementations is not needed
(we only talk to ourselves); the audit status is a known risk.

1. The responder (`suite peer pair`, no code) draws a 6-digit code
   uniformly (rejection sampling), shows it, opens a 120 s window and sets
   `pair=1` in TXT.
2. The initiator (`suite peer pair --code NNNNNN`) connects; both send
   `Hello` with purpose *pair*.
3. SPAKE2 with roles A = initiator, B = responder; password = the code's
   six ASCII digits; identities `"peer-link/1/" ‖ peer_id` of each side.
   Each sends its 33-byte message in `PairMessage`.
4. `T = SHA-256("peer-link pair 1" ‖ len ‖ Hello_i ‖ len ‖ Hello_r ‖ msg_a ‖ msg_b)`,
   where each `len` is the `u32 BE` length of the encoded `Hello` that
   follows (the SPAKE2 messages have a fixed length).
5. HKDF-SHA256 (RFC 5869), `IKM = K` (SPAKE2 output), `salt = T`:
   `"peer-link 1 confirm i"`, `"peer-link 1 confirm r"` (32 bytes each),
   `"peer-link 1 pairing key"` (32 bytes).
6. Key confirmation (RFC 9382, section 4, recommends it): the initiator
   sends `PairConfirm(HMAC-SHA256(kc_i, T))`; the responder checks it in
   constant time, then sends its own; the initiator checks it.
7. Both open a session (5.2) with the new pairing key and exchange
   `PeerInfo`. Each side stores `(peer_id, name, pairing_key)`.

The code is single use: the responder burns it as soon as the first
`Hello` with purpose *pair* arrives, whether that attempt succeeds or not,
and when the window expires. (A stray client that speaks the protocol can
therefore spend a code; the user then shows a new one.) An active attacker gets exactly one online guess per code
(the SPAKE2 property), so success odds are 10^-6 per code shown; no
offline dictionary attack is possible. [Certain for the property as the
crate documents it]

### 5.2 Sessions

1. Initiator `Hello(purpose = session, peer_id_i, nonce_i)`; the responder
   looks up `peer_id_i` in its store (unknown: `Abort(not paired)`) and
   answers `Hello(peer_id_r, nonce_r)`. The initiator checks `peer_id_r` is
   the peer it meant to reach.
2. `salt = SHA-256("peer-link session 1" ‖ len ‖ Hello_i ‖ len ‖ Hello_r)`
   (`len` as in 5.1);
   HKDF-SHA256 with `IKM = pairing_key`: `"peer-link 1 i->r"` and
   `"peer-link 1 r->i"`, 44 bytes each (32-byte key + 12-byte IV).
3. Each side's first sealed record is `PeerInfo`. A peer is authenticated
   only once its `PeerInfo` opens; any other message first is an error.

Replay protection:

- **In-session**: strictly increasing `seq` (4.2).
- **Across sessions**: both nonces are fresh per session, so a record
  recorded in an old session does not open under new keys.
- **Reflection**: one key per direction, so a record sent back to its
  sender does not open.

Limits, stated plainly: there is no forward secrecy. Whoever steals a
stored pairing key can read recorded sessions of that pair. The content is
low-value (device addresses and handoff commands), and an ephemeral
Diffie-Hellman step can be added in version 2. [Derived]

### 5.3 Key storage

Pairing keys live in the system keychain (macOS: generic password items,
service `audio-suite.peer-link`, account `peer:<hex id>`; the own id under
account `self`). The store sits behind the `KeyStore` trait; tests use an
in-memory store.

### 5.4 Randomness and time

The core never reads the clock or the OS RNG (architecture rule 1). Codes,
nonces, handoff ids and SPAKE2 scalars come from an injected `Entropy`; the
OS RNG adapter (`getrandom`) lives behind a feature. Time is passed in as
milliseconds on a monotonic clock.

## 6. Handoff state machine

One machine per handoff, owned by a per-peer `HandoffManager` that allows
at most one handoff per device address.

```
TAKER (pull)                             RELEASER
TakeRequest ───────────────────────────► Releasing   (device: disconnect)
AwaitReleased                            ├ fail ──► Refused(device error / not holder)
                     ◄──────── Released  └ ok
Acquiring  (device: connect)             AwaitTaken
├ ok ─────────── Taken ────────────────► done: Moved
└ fail/timeout ─ TakeFailed ───────────► Reclaiming (device: connect)
  done: Failed                           ├ ok ──► done: RolledBack
                                         └ fail ► done: RollbackFailed
```

Push (`--give`): the releaser sends `GiveOffer`, the taker answers `Ready`
(or `Refused(busy)`), then the same path from `Releasing`.

A taker whose Bluetooth is off could only fail the connect after the
release. So it starts no pull, and answers a `GiveOffer` with
`Refused(device error)`; nothing is released. Its connect fails at once
rather than waiting out the page timeout.

Default timeouts (configurable) [Guessing, to be tuned in the live test]:

| Waiting side | For | Timeout | On expiry |
|---|---|---|---|
| releaser | `Ready` after `GiveOffer` | 10 s | done: TimedOut |
| releaser | own disconnect | 8 s | `Refused(timeout)`, then reclaim |
| taker | `Released` | 15 s (> releaser's 8 s) | `Cancel(timeout)`, done: TimedOut |
| taker | own connect | 15 s | `TakeFailed(timeout)`, done: Failed |
| releaser | `Taken` after `Released` | 20 s (> taker's 15 s) | reclaim |
| releaser | own reconnect (rollback) | 15 s | done: RollbackFailed |

Rules [Derived]:

- **Rollback** belongs to the releaser: it is the only side that knows the
  device worked a moment ago. It reconnects on `TakeFailed`, on `Cancel`
  after its release, on the `Taken` timeout, and when the link to the taker
  drops after `Released`.
- **Late results**: if the taker's connect succeeds after it has already
  sent `TakeFailed`, it disconnects again, so the device does not end up
  on both Macs (multipoint) or fight the rollback.
- **Cancel** before the release: the releaser stops; after the release:
  it rolls back.
- **Both sides claim** (the two Macs start a handoff of the same device at
  the same time, in any combination of `TakeRequest` and `GiveOffer`): the
  initiation from the peer with the **lower peer id** wins. The other side
  drops its own handoff (done: Conflict) and handles the winner's message
  normally. The winner answers the loser's message with
  `Refused(conflict)`. Both sides apply the same rule, so they agree
  without a further round trip.
- **Not the holder**: a `TakeRequest` to a Mac where the device is not
  connected is refused with `not holder` (the disconnect call reports it).
- **Already here**: a connect on a device that is already connected counts
  as success.
- **RollbackFailed** is its own terminal state: the device may be connected
  nowhere. The CLI says so and tells the user how to reconnect by hand.

### 6.1 Sessions in the app (M8.2) [Derived]

The CLI opens one session per command. The tray app keeps one
authenticated session per paired peer instead (`supervisor.rs`, driven by
`net::Node`), so the window can show which Macs are online and where each
device is, and a move starts without a handshake:

- **Who dials.** Both Macs learn each other's address from discovery (or
  from pairing). The peer with the **lower peer id** dials at once; the
  other waits 3 s (`higher_id_grace_ms`) and then dials too, so a link
  comes up even when only one side can see the other.
- **Crossing sessions.** If both dial at the same time, two sessions come
  up. Each side keeps the session dialed by the lower peer id and closes
  the other with `Bye`; two sessions dialed by the same side mean that side
  gave up the old one, so the newer wins. Both sides apply the same rule,
  so they agree without a further message.
- **Retry.** A failed dial waits 1 s, doubling up to 30 s. A session that
  closes within 15 s of opening counts as a failure (a peer that keeps
  closing does not cause a dial loop); one that lived longer is redialed at
  once. New addresses from discovery restart the wait.
- **Liveness.** A `Ping` goes out when nothing was heard for 5 s; with
  nothing heard for 15 s the session is closed and the link-loss rules of
  section 6 apply (the releaser rolls back after `Released`).
- **Handoffs wait for the link.** A move started while the peer is not
  connected waits up to 8 s for a session (dialing at once, without grace
  or backoff), then fails with "could not reach". A move that reached a
  session just as it dropped is queued for the next one.
- **The pairing connection stays open** as the first session, so a fresh
  pair is online at once.
- **Pairing window across connections.** All connections accepted while a
  window is open share it: the first pairing `Hello` burns the code, a
  session `Hello` from an already paired peer does not touch it.
- **No new messages in version 1.** The device list a peer shows is built
  from this Mac's paired devices and `DeviceQuery`/`DeviceState` for each,
  sent when a session opens, every 10 s, and after each handoff. Over a
  version 2 session the same exchange goes by opaque device id
  (`DeviceWhere`/`DeviceThere`, [phone-handoff.md](phone-handoff.md),
  section 5.3), so that no address crosses it.

### 6.2 One handoff per device per computer [Derived]

`HandoffManager` guards one session. A node can have several (two peers,
or an old session still rolling back next to its replacement), so a
process-wide claim table (`net::DeviceClaims`) allows one handoff per
device address across all of them: a `TakeRequest` or `GiveOffer` for a
device another session works on is answered `Refused(busy)`.

## 7. Failure cases

| Case | Behaviour |
|---|---|
| Wrong code | confirmation MAC mismatch → `Abort(bad code)`, code burnt, nothing stored |
| Second try with the right code after a wrong one | refused: the code is single use |
| Code expired | `Abort(not pairing)` |
| Unknown peer opens a session | `Abort(not paired)` |
| Peer id in `Hello` is not the expected peer | initiator closes |
| Tampered, replayed, reordered, reflected record | AEAD or `seq` check fails → session closes |
| Version ranges do not overlap | `Abort(version mismatch)` |
| Device not on the releaser | `Refused(not holder)` |
| Release fails | `Refused(device error)`; device stays on the releaser |
| Taker cannot connect | `TakeFailed` → releaser rolls back |
| Link drops after `Released` | releaser rolls back; taker finishes its own connect and reports locally |
| Both claim | lower peer id wins; the other gets `Conflict` |
| Rollback fails | `RollbackFailed`, user told to reconnect by hand |

## 8. Live-test plan (needs the user)

A **second Mac is required** for every live step: pairing needs two
identities (one per user keychain), and every handoff needs two Macs paired
with the device. Start each Mac's listener with `suite peer listen
--dry-run` first and use only `handoff --dry-run` against it, so the
protocol path is checked before any device moves. A dry-run listener
answers as if it released; a real `handoff` against it would make the
taker connect while the releaser kept the device. Restart both listeners
without `--dry-run` before any real move.
For HID, keep a **spare input device** (a wired keyboard or the built-in
one on a laptop) on both Macs, since a failed rollback can leave a Mac
without its keyboard.

| # | Test | Pass when |
|---|---|---|
| L0 | (no live step) one Mac cannot pair with itself: both processes share the keychain identity and the protocol refuses a peer with its own id | covered by the CLI tests over 127.0.0.1 with fakes |
| L1 | pair the two Macs; wrong code once, then a fresh code | wrong code refused, fresh code pairs; both show up in `suite peer list` |
| L2 | headphones: `handoff --dry-run`, then real pull and push | audio moves; time from command to audio on B measured |
| L3 | headphones: does the device page A again after A's release? | B wins within the timeout in 10 of 10 tries |
| L4 | `openConnection` brings A2DP up without user action | audio route switches to the headphones on B |
| L5 | Magic Keyboard: pair with A and B (cable), then direct reconnect | tells whether the peripheral keeps two bonds |
| L6 | Magic Keyboard/Trackpad/Mouse handoff both ways, key press during the switch | device moves, or the fallback instruction appears |
| L7 | pull the network cable on A after `Released` | A rolls back within 20 s |
| L8 | both Macs run `handoff` of the same device at once | one wins, the other reports Conflict |
| L9 | IOBluetooth calls run on a worker thread of the CLI, which has no run loop | `openConnection`/`closeConnection` return and take effect; if not, move device calls to the main thread with a run loop |

## 9. The "Devices" tab (M8.2)

The tray app's window has a third tab, "Devices" (`apps/desktop/ui/peers.js`,
`suite_desktop_core::handoff`):

- **Off by default.** "Move Bluetooth devices between my Macs" starts the
  node (keychain identity, a TCP listener on any port, Bonjour
  `_audiosuite-peer._tcp`). The switch is saved in `peer-link.json` next to
  the app's settings. A failure (keychain denied) shows "Not available"
  with the reason; the rest of the app is unaffected.
- **In the background.** While the switch is on, a thread of the tray app
  browses and advertises about once a second (`pair=1` follows the pairing
  window) and feeds every address it sees from a paired Mac to the node,
  also from a Mac that is showing a code. Paired Macs therefore reconnect
  after either app restarts (including launch at login) without the
  window being open.
- **Pair a Mac**: shows the six-digit code and its remaining time on this
  Mac; the other Mac types it under "Or type the code shown on the other
  Mac" (a picker appears when several Macs show a code).
- **My Macs**: each paired Mac with online / connecting / offline and the
  last connection error; "Forget" (two clicks) deletes its key here.
- **Bluetooth devices**: this Mac's paired devices, where each one is
  (here, on another Mac, moving), and per online Mac "Move to <Mac>" (when
  it is here) or "Bring here from <Mac>" (when that Mac has it, or has not
  answered yet).
- **Activity**: the last five handoffs, with the HID re-pair hint of
  section 2.3 when an Apple peripheral did not come over.
- **Dry run**: with `AUDIO_SUITE_PEER_DRY_RUN=1` in the app's environment
  every disconnect and connect is only logged, as with the CLI's
  `--dry-run`.

The app's `Info.plist` lists `_audiosuite-peer._tcp` under
`NSBonjourServices` and carries `NSBluetoothAlwaysUsageDescription`. The
app and `suite peer` on the same Mac share one keychain identity: they are
the same peer, so only one of them should listen at a time.
