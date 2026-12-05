# Phone handoff: moving Bluetooth headphones between the Mac and the iPhone

Status: T3A delivers the design, the protocol (peer-link version 2) and the
Mac side; T3B the iPhone side on top of it (section 10, which also says
where that build differs from this design). All with tests and no live
test yet. Scope: macOS and iOS only.

Tags follow [architecture.md](architecture.md): **[Certain]** read or run
during the work, **[Likely]** general knowledge recalled and not reopened,
**[Derived]** a design choice worked out here, **[Guessing]** an estimate
that only a live test can settle. Clean-room: the sources are listed in
[clean-room.md](clean-room.md), section "Phone handoff".

## 1. What the user gets

In the iPhone app the user picks Bluetooth headphones that are paired with
the Mac and taps **Move to iPhone**. The Mac lets go of them and keeps them
from coming back; the headphones connect to the iPhone. **Back on the Mac**
connects them on the Mac again.

- It is started on the phone and needs no audio stream: the phone talks to
  the Mac over the peer-link control channel, which is up whenever both
  run (section 6.4), whether or not the Mac is sending audio to the phone.
- It is designed for any Bluetooth headphones that are paired with both
  devices, not only AirPods. What the phone can do for its part depends on
  the headphones (section 3); whether a given model moves over at once is
  what the live test measures (section 9).
- The phone reports what happened, not what was hoped for: moved, back on
  the Mac, or connected nowhere (section 8).
- On the Mac, the Activity feed gets one line when a phone takes or
  returns headphones.

## 2. What the platforms allow, and what Apple's documentation says

### 2.1 macOS: full control over paired devices [Certain]

`IOBluetoothDevice`, read in Apple's documentation and in the public
headers (through the `objc2-io-bluetooth` 0.3.2 bindings):

| Call | What the documentation promises |
|---|---|
| `+pairedDevices()` | "Gets an array of all of the paired devices on the system." "The paired devices are currently NOT stored per user, so this is all devices paired by any user." |
| `-isConnected` | "Indicates whether a baseband connection to the device exists." |
| `-closeConnection()` | "Close down the baseband connection to the device." "This method is synchronous and will not return until the connection has been closed (or the command failed)." |
| `-openConnection()` | "Create a baseband connection to the device." Synchronous; "will proceed without authentication required, and using the default page timeout value"; since OS X 10.7 an existing connection is reported as an error |

This repository already uses these calls (`crates/bt-idle`, the Mac-to-Mac
handoff of `docs/m8-spec.md`, section 2.1). The same limits apply: no
public API to unpair a device, to read or write link keys, or to choose a
profile.

### 2.2 iOS: no API for a classic audio connection [Certain]

An iOS app has no API that connects or disconnects a classic (BR/EDR)
audio accessory as such: nothing takes the paired device and opens or
closes its audio profiles, and nothing disconnects it. The nearest thing
is an indirect request over a Bluetooth LE connection, which the system
may follow (section 2.3). What I read:

- The AVFAudio headers of the iPhoneOS 27.2 SDK list Bluetooth ports
  (`AVAudioSessionPortBluetoothA2DP`, `...BluetoothHFP`,
  `...BluetoothLE`) and category options that make paired devices
  *available as routes*. A search of those headers for "Bluetooth" found no
  call that connects or disconnects one.
- `AVAudioRoutingArbiter.h` (macOS 11+, `API_UNAVAILABLE(ios, ...)`)
  describes the automatic switching: "Audio routing arbitration is a feature
  of Apple operating systems for automatically connecting wireless
  headphones to the best audio source device in a multi-product
  environment. ... This feature is limited to select Apple and Beats
  wireless headsets." That is the mechanism behind AirPods switching by
  themselves; it is not an API an iPhone app can call for other headphones.
- What exists for an app is **observing** and **asking the system**:
  - `AVAudioSession.routeChangeNotification`: "A notification the system
    posts when its audio route changes." "The system posts this
    notification on a secondary thread." Reasons include
    `newDeviceAvailable` ("a user action, such as plugging in a headset,
    has made a preferred audio route available") and
    `oldDeviceUnavailable`. The article *Responding to audio route
    changes*: "When a new device becomes available, you ask the audio
    session for its `currentRoute` to determine where the audio output is
    currently routed."
  - `AVRoutePickerView`: "a button that users tap to stream audio/video
    content to a media receiver ... the system presents a popover that
    displays all of the nearby AirPlay devices that can receive and play
    back media." Whether Bluetooth headphones appear in that picker is not
    stated on that page; opening Settings > Bluetooth is the fallback that
    always works. [Guessing about the picker: live-test item P7]

### 2.3 iOS: what Core Bluetooth can do for dual-mode headphones [Certain]

- `CBCentralManager.connect(_:options:)`: "Establishes a local connection
  to a peripheral." "Attempts to connect to a peripheral don't time out."
- `CBConnectPeripheralOptionEnableTransportBridgingKey` (iOS 13.0 and
  later): "An option to bridge classic Bluetooth technology profiles, if
  already connected over Bluetooth Low Energy." "This option tells the
  system to connect non-GATT profiles on classic Bluetooth devices, if
  there is a low energy GATT connection to the same device. ... A `YES`
  value instructs the system to bring up classic transport profiles when a
  low energy transport peripheral connects."
- WWDC 2019 session 901, *What's New in Core Bluetooth* (transcript): "We've
  merged the two layers together, and now, you have transparent access to
  both BR/EDR and low energy without doing anything." "Bridging works by
  taking advantage of low energy proximity to bring up BR/EDR profiles such
  as A2DP, HFP, AVRCP. This will work on all devices that support CTKD
  [Cross Transport Key Derivation] ... we'll try to connect over low energy
  to your device. If we find it, then we'll immediately page out over
  BR/EDR and connect as many profiles as we can." For outgoing connections
  to a BR/EDR device: "if your app is in foreground, then we'll try to make
  a connection out to that device for you. We'll page the device."

So the phone **can** ask for a classic audio connection, under conditions:
the headphones have a Bluetooth LE side that the phone can find, they
support CTKD (paired once for both transports), and the app is in the
foreground. "Some dual-mode headphones" is what the documentation
supports; which ones has to be measured [Guessing: live-test item P5].

### 2.4 Bluetooth background [Likely, recalled, not reopened]

A2DP, AVRCP and HFP run over the classic transport. A dual-mode headphone
has one controller for both transports; with CTKD (Bluetooth 4.2) one
pairing derives the link keys of both. A headphone that loses its link
pages the last host again or tries the next one it remembers; multipoint
models hold two links at once. An LE peripheral is identified by its
address (public, or static random); one that uses a resolvable private
address can only be recognised by a bonded peer.

## 3. Strategy: three layers

### Layer 1: the Mac releases and keeps the device away (always)

The Mac disconnects the device and, for a **hold-off window** (30 s by
default), disconnects it again whenever it connects back to the Mac. This
is what makes "tap on the phone" work for headphones that would otherwise
snap back to the Mac, which is the last host they were connected to. It
needs nothing from the phone but the request, and nothing from the audio
stream.

### Layer 2: the phone asks for the connection over LE (when linked once)

The user links the headphones once in the app (a picker of LE peripherals
found by Core Bluetooth). The app remembers the LE peripheral for that
device. On a move, the app connects to it with
`CBConnectPeripheralOptionEnableTransportBridgingKey: true`, and iOS pages
the headphones over BR/EDR and brings up the audio profiles (section 2.3).

### Layer 3: the phone watches the audio route, and helps (always)

Independently of layer 2 the app watches `AVAudioSession` route changes.
When the headphones appear as an output route, the move has succeeded. If
they have not appeared a few seconds after the Mac let go, the app shows
one clear hint with one tap: open Settings > Bluetooth (or the route
picker, once live-test item P7 says whether it lists them). A connection
the user makes by hand is caught by the same route watch.

[Derived] The phone runs layers 2 and 3 from the moment it sends the
request. Layer 2 is tried at once; the hint waits a few seconds, so that
headphones which connect by themselves are not interrupted by a hint.

### What success means on the phone

The headphones are an output route of the audio session: a port of type
Bluetooth A2DP, HFP or LE whose name is the device's name [Derived]. The
app knows the name from the Mac's list (section 5).

### The way back: phone to Mac

The phone asks the Mac to connect the device (`openConnection`). The Mac
pages the headphones. Multipoint headphones accept while they stay
connected to the phone; many single-point headphones accept too and move
to the Mac. A headphone that refuses is reported as it is: the Mac answers
`Failed(device error)` and the phone says to pick the Mac on the
headphones, or to switch them off and on, and to try again. The phone
cannot disconnect them from its side (section 2.2).

## 4. Flows

### 4.1 Mac to phone

```
iPhone                                Mac
ReleaseToMe {id, device} ───────────►  disconnect the device
                                       │ fails: not here / Bluetooth error
                                       ◄──────── DeviceEvent Failed(reason)        final
                                       │ ok: the hold-off starts
                                       ◄──────── DeviceEvent Released
connect over LE (layer 2)              │ the device connects back to the Mac:
watch the audio route (layer 3)        │   disconnect it again, the window anew
                                       ◄──────── DeviceEvent KeptAway
ReleaseReport {id, got: true} ───────►  done: moved to the phone
ReleaseReport {id, got: false} ─────►  connect the device again
                                       ◄──────── DeviceEvent BackOnMac / Nowhere  final
no report before the window ends ───►  done: released, not confirmed
                                       ◄──────── DeviceEvent HoldOffEnded         final
```

The hold-off ends with the phone's report or with the window, whichever
comes first. If the phone cannot get the headphones and the user gives up,
it reports `got: false`; the Mac then connects the device again and
answers `BackOnMac`, or `Nowhere` when that fails.

[Derived] **Silence is not a failure.** The Mac rolls a release back only
on an explicit `got: false`. When the phone says nothing, or its link
drops, the hold-off just runs its window. The app may have been suspended
while the user already wears the headphones; reconnecting them to the Mac
then would pull them off the user's head. (This differs from the Mac-to-Mac
handoff, where a silent taker rolls the release back, because a Mac can
always say whether its connect worked.)

`Released` and `KeptAway` are progress; `HoldOffEnded`, `BackOnMac`,
`Nowhere` and `Failed` end a release; `Connected` and `Failed` end a
take-back. On the Mac a release is recorded as `MovedToPeer` (the phone
reported), `Released` (the window ran out first), `BackHere` or `Nowhere`
(after a give-up), `Interrupted` (a take-back, a Mac-to-Mac handoff or a
newer session ended the hold-off first) or `Failed(reason)`; a take-back
as `BackHere` or `Failed(reason)`. A device call that returns after its
deadline may follow a `Failed(timed out)` with the true end (`BackOnMac`,
`Nowhere`, `Connected`): the last event of a request is the one that
counts.

### 4.2 Phone to Mac

```
iPhone                                Mac
ConnectThere {id, device} ──────────►  connect the device
                                       ◄──────── DeviceEvent Connected
                                       │ or
                                       ◄──────── DeviceEvent Failed(reason)
```

## 5. Protocol: peer-link version 2

The messages ride on peer-link as it is (`docs/m8-spec.md`, section 4):
TCP, `bridge-proto` framing, sealed records of the authenticated session.
They carry no address.

### 5.1 Versioning

- This build speaks versions 1 and 2 (`PROTOCOL_VERSION = 2`,
  `MIN_PROTOCOL_VERSION = 1`) and advertises `v=2`.
- Version 2 adds the eight messages below and the reason `UnknownDevice`.
  The message set is fixed per version (`m8-spec.md`, section 4.5): a
  version 2 message in a version 1 session is a protocol error, and the
  connection refuses to send one into such a session. So an older phone or
  Mac never sees a code it does not know.
- A version 2 phone with a version 1 Mac (or the other way round) gets a
  version 1 session: Mac-to-Mac handoffs work, the phone handoff does not.
  The phone sees the negotiated version and says that the Mac needs an
  update. [Derived]

### 5.2 Devices are named by an opaque id

A device is a 16-byte **device id**, not its Bluetooth address:

- `id = HKDF-SHA256(ikm = pairing key of the two peers, info = "peer-link 2
  device id" ‖ address)[0..16]`.
- It is stable for a pair of peers across sessions and restarts, so the
  phone can keep its LE link to it. Another pair (another phone, or a Mac)
  gets other ids for the same device.
- The Mac resolves an id by computing the ids of its paired devices.
- The address is in no version 2 message, no log line and no UI text.
  That includes the exchange with which Macs learn where their devices
  are: over a version 1 session it is `DeviceQuery`/`DeviceState` by
  address; over a version 2 session it is `DeviceWhere`/`DeviceThere` by
  the same opaque id. A device without a name, or one whose "name" is its
  address in any spelling (`aa:bb:cc:dd:ee:ff`, dashed, dotted or bare
  hex: whatever is left after dropping `:`, `-`, `.` and blanks is 12 hex
  digits), is listed as "Bluetooth device". The same rule names it in the
  Mac's own records.

[Derived] This is privacy hygiene, not a security boundary: the session is
authenticated and encrypted either way.

### 5.3 Messages

| Code | Message | Fields | Sent by |
|---|---|---|---|
| `0x40` | `DeviceList` | | peer: "send me your devices" |
| `0x41` | `Devices` | `problem u8` (0, or a `Reason` code), `count u8`, then `count` × `id [16]`, `kind u8`, `connected u8`, `name str` | Mac: the answer |
| `0x42` | `ReleaseToMe` | `id [16]`, `device [16]` | peer: "disconnect it there, I take it" |
| `0x43` | `ReleaseReport` | `id [16]`, `device [16]`, `got u8` | peer: "I have it" (1) or "I give up" (0) |
| `0x44` | `ConnectThere` | `id [16]`, `device [16]` | peer: "connect it there" |
| `0x45` | `DeviceEvent` | `id [16]`, `device [16]`, `event u8`, `reason u8` (0, or a `Reason` code) | Mac: an answer, or a later change |
| `0x46` | `DeviceWhere` | `device [16]` | either: "is it paired there, and connected?" |
| `0x47` | `DeviceThere` | `device [16]`, `paired u8`, `connected u8` | the answer (an unknown id: 0, 0) |

- `id` is the requester's 128-bit request id (as the `handoff_id` of the
  Mac-to-Mac handoff). Every event names the request it belongs to.
- `kind` is 1 audio, 2 HID, 3 other (`DeviceKind`). The list holds every
  paired device, sorted by name, at most 32; the phone decides what to
  show (headphones and speakers first).
- `Devices` with a `problem` has no entries: the Mac could not read its
  Bluetooth devices.
- Events: 1 `Released`, 2 `KeptAway`, 3 `HoldOffEnded`, 4 `BackOnMac`,
  5 `Nowhere`, 6 `Connected`, 7 `Failed`. Only `Failed` carries a reason.
- Reasons: those of `m8-spec.md`, section 4.4, and 12 `UnknownDevice`.
  A release fails with 1 (not connected there), 2 (busy), 3 (Bluetooth
  error), 4 (timed out) or 12 (unknown id); a take-back with 2, 3, 4, 6
  (not paired with the Mac) or 12.
- The list is pulled, not pushed: the phone asks when it shows the screen
  and after each request.
- `DeviceWhere`/`DeviceThere` replace `DeviceQuery`/`DeviceState` between
  two peers of version 2, whoever they are, so that a phone never
  receives an address, not even in a question. A phone answers "not
  paired, not connected": it has no devices.
- A Mac-to-Mac handoff over a version 2 session starts with that
  question too. Only a peer that says it has the device (paired, for a
  push; connected, for a pull) is sent the address-bearing `GiveOffer` or
  `TakeRequest`. A phone answers "not paired": the handoff is refused
  with `not paired` (push) or `not holder` (pull), nothing changed, and
  no address left the Mac. This holds for the app's "Move to" and "Bring
  here from" actions and for `suite peer handoff`, in a dry run and for
  real. A peer that does not answer within 5 s is refused `timed out`;
  one whose link drops is `LinkLost`.

### 5.4 Rules [Derived]

- **One request per device at a time.** A second request for a device
  with a running device call is answered `Failed(busy)`, and so is a
  release for a device that is held off, whichever of the Mac's sessions
  holds it off. The first request runs on.
- **A request id is used once.** A request repeated under its own id is
  refused `Failed(busy)`, whether the first one still runs or ended
  earlier (the Mac remembers the last 128 ended ids per session): nothing
  is started for it, and the first one's line on the Mac keeps its real
  end. A report must name the request and the device. The Mac serves it
  on whichever session it arrives: the one that started the release, or,
  when that session is gone, the one that receives it (section 6.2). A report for a request the Mac does not
  know, or for another device, is ignored.
- **The requester owns the outcome on its side.** The Mac's events tell
  what happened on the Mac; whether the headphones are on the phone is
  what the phone observes, and reports.
- **Take-back ends a hold-off.** A `ConnectThere` for a held-off device
  ends the hold-off, on this session or on another one (the Mac tells
  `HoldOffEnded` for the old request) and connects the device.
- **No answer to a failed list read.** A `DeviceList` the Mac cannot
  serve gets no reply; the phone asks again.
- **Every refusal ends the request.** A `Failed(busy)` from the Mac, for
  whatever reason, also ends the request on the Mac: its record there is
  `Failed(busy)`, never "running" for good.
- **A bounded queue.** The Mac answers the peer's messages after reading
  its device list, one read at a time. At most 32 messages wait for a
  read; a request beyond that is refused `Failed(busy)` at once (a list
  or location question beyond it is dropped: the peer asks again). A
  peer that sends faster than the read finishes cannot make the queue
  grow.
- **Location questions are cheap.** A `DeviceWhere` about a device that
  is already waiting for an answer is not queued twice. Once the session
  has read its list, any `DeviceWhere` about a device of this computer is
  answered at once from that list (which only maps ids to devices) with
  the device's state read now, so a refresh that asks about every paired
  device costs no read. An id this computer cannot name needs a read to
  say so, once per batch.
- **A report never waits for a read.** A `ReleaseReport` is matched by
  peer and request id, against this session's requests and the hold-offs
  of the peer, without reading the device list: it is served even while a
  list read is slow.
- **Nothing to close, and the peer has it.** A release whose disconnect
  finds no connection to close is `Failed(not holder)`, unless the peer
  reported `got` meanwhile: then the headphones left for the phone on
  their own, and the request ends as moved.

## 6. The Mac side (T3A)

### 6.1 One machine per session, one entry per device

`peer_link::handoff::phone::PhoneHandoff` is sans I/O and clock-free, like
the Mac-to-Mac `HandoffManager`: time comes in as milliseconds, device
calls leave as actions, their results and the observed connection state
come back in.

```
             ReleaseToMe
                 │ disconnect
           ┌─────▼─────┐  fail     Failed(reason)         done: Failed(reason)
           │ Releasing │───────►
           └─────┬─────┘  ok
                 │ Released
           ┌─────▼─────┐  device back ──► disconnect ──► KeptAway
           │  Holding  │◄─────────────────────┘   (window restarts)
           │           │
   report got=true ────┼──► done: MovedToPeer
   report got=false ───┼──► connect ──► BackOnMac    done: BackHere
           │           │            └─► Nowhere      done: Nowhere
   window over ────────┼──► HoldOffEnded             done: Released
   take-back, another ─┼──► HoldOffEnded             done: Interrupted
   handoff             │
           └───────────┘

ConnectThere ──► connect ──► Connected  done: BackHere
                           └─► Failed    done: Failed(reason)
```

Budgets: a disconnect gets `Timeouts::release_ms` (8 s), a connect
`acquire_ms` (15 s), the reconnect after a give-up `reclaim_ms` (15 s).
A call that does not return in time is reported as failed at once and
tracked until it returns, so that a late result becomes the matching event
(a release that lands late reconnects the device; a connect that lands
late is reported `Connected`).

The hold-off window is `Timings::hold_off_ms` (30 s), read every
`poll_ms` (500 ms) with `isConnected`. Each time the device is
disconnected again the window starts anew, but one hold-off never lasts
longer than four windows: the user may want the device on the Mac after
all.

### 6.2 A hold-off outlives its session

The phone app can be suspended (the user locks the phone), and the Mac
closes a session that stays silent for 15 s. The hold-off must not end
with it. So:

- A session's runner is not done while it holds a device off; its thread
  keeps polling and disconnecting until the window ends.
- Hold-offs are registered per device for the whole node
  (`net::HoldOffs`, next to the device claims), with the session, the peer
  and the request that asked for it. A request on a newer session for the
  same device ends the older session's hold-off, which the older session
  notices before its next poll. Without this, a replacement session that
  just connected the device at the phone's request would see it
  disconnected again by the old one.
- A `ReleaseReport` that arrives on a newer session is matched by peer,
  request id and device against that registry, and has the effect it
  would have had on the old session: `got: true` ends the hold-off as
  moved; `got: false` reconnects the device from the new session, which
  also sends `BackOnMac` or `Nowhere` (the old link is gone). The request's
  line on the Mac ends as it would have.
- A Mac-to-Mac handoff that takes the device ends the hold-off whatever
  protocol version that session speaks.
- Forgetting the peer on the Mac ends its hold-offs at once (section 7):
  the session that keeps them notices and reports them as interrupted.
  A peer that was forgotten cannot register a hold-off until it is paired
  again, so also a release whose disconnect was still running when the
  peer was forgotten does not start one when it returns.
- Every session of one listener (`suite peer listen`) shares one table of
  device claims and one of hold-offs, and has its own serial in them, as
  the sessions of the app's node do. Two sessions of a listener therefore
  never run calls on one device at once, and one cannot end the other's
  hold-off.

### 6.3 Together with the Mac-to-Mac handoff

- Every device call of a phone request holds the device claim, as a
  Mac-to-Mac handoff does: the first disconnect, the re-disconnect of a
  device that came back, and the reconnect after a give-up. A handoff
  that wants the device meanwhile is refused `busy`. If another session
  holds the claim when the phone handoff needs a call, the call waits
  until the claim is free. It is started only if, at that moment, its
  request still stands: a re-keep whose hold-off was ended meanwhile (the
  phone took the device back, another handoff took it) is never started,
  however the claim frees. If the call's deadline passes while it waits,
  the request ends as it would after a timed-out call, and the call is
  not run after all. The machine's deadlines are checked before such a
  retry, so a deadline that passed during the wait counts.
- A hold-off alone holds no claim. A Mac-to-Mac handoff that takes the
  device ends it: the hold-off is dropped from the registry and the phone
  is told `HoldOffEnded` (the request ends as `Interrupted`).

### 6.4 The channel does not depend on streaming

The phone reaches the Mac over peer-link: an authenticated TCP session
that the node keeps up in the background (`supervisor.rs`,
`m8-spec.md`, section 6.1). It has nothing to do with the audio stream
between the Mac and the receiver app; the node is on as soon as "Move
Bluetooth devices" is turned on in the Mac app. For the same reason the
commands are not added to the receiver's control protocol
(`protocol.md`, section 5): that one exists only while the Mac sends
audio, and it is not authenticated.

### 6.5 Where the code is

| What | Where |
|---|---|
| Messages, version, `Reason::UnknownDevice`, `DeviceEvent` | `crates/peer-link/src/message.rs` |
| Version check of both directions | `crates/peer-link/src/connection.rs` |
| `DeviceId`, `DeviceEntry::list`, `DeviceIds` | `crates/peer-link/src/device.rs` |
| The machine, `Request`, `Outcome`, `Timings`, `Action` | `crates/peer-link/src/handoff/phone.rs` |
| Serving it in a session: list reads, resolution, polling, the registry | `crates/peer-link/src/net/runner.rs` (`Phone`) |
| Hold-offs across sessions | `crates/peer-link/src/net/claims.rs` (`HoldOffs`) |
| The node: `NodeConfig::phone_timings`, `PhoneHandoffRecord`, `NodeSnapshot::phone_handoffs` | `crates/peer-link/src/net/node.rs` |
| The CLI listener (`suite peer listen`) serves it too; its sessions share `Shared` (claims, hold-offs, session serials) | `crates/peer-link/src/net/flows.rs` (`serve`) |
| The tab's view: `PhoneActivityView`, `PeersView::phone_activity` | `apps/desktop-core/src/handoff.rs` |
| The Activity line | `apps/desktop-gpui/src/core/activity.rs` |

The OS stays behind `DeviceControl` (already the case: `IoBluetoothControl`
on macOS, `FakeDevices` and `DryRunDevices` in tests). No test needs
hardware.

### 6.6 Settings and dry run

- The hold-off window and the poll interval are `NodeConfig::phone_timings`
  (`Timings { hold_off_ms: 30_000, poll_ms: 500 }`). The device call
  budgets are the handoff `Timeouts`. None of them is a user setting yet.
- `AUDIO_SUITE_PEER_DRY_RUN=1` in the Mac app's environment, and
  `--dry-run` of `suite peer listen`, keep every device where it is: the
  disconnects and connects of the phone handoff are recorded, not made.
  The phone still gets the events, so the protocol can be tried safely.

## 7. Security

- **Authenticated, or nothing.** Every version 2 message is a sealed
  record of a peer-link session (SPAKE2 pairing with a one-time code,
  HKDF, ChaCha20-Poly1305, per-direction keys, sequence numbers;
  `m8-spec.md`, section 5). A peer that is not paired gets no session
  (`Abort(not paired)`) and so cannot list, disconnect or connect
  anything. There is no unauthenticated command.
- **Pairing is the consent.** A paired phone may list this Mac's paired
  Bluetooth devices and disconnect or connect them, as a paired Mac
  already may. "Forget" on the Mac ends that, including any hold-off the
  phone still has on a device.
- **A phone never receives an address.** Not in the device list, not in
  a question, and not through a Mac-to-Mac handoff started toward it: the
  handoff asks by id first and is refused when the phone answers that it
  has no devices.
- **What a paired phone could do.** It can disconnect any paired device,
  a keyboard included, for as long as a hold-off lasts (at most four
  windows). [Derived] The Mac does not restrict requests to audio
  devices: a headphone whose class is not "Audio/Video" would otherwise be
  impossible to move. The phone app shows audio devices first; the risk is
  the same as for a paired Mac.
- **Addresses stay on the Mac.** The phone learns opaque ids only
  (section 5.2); the node's records carry names, and only names.
- **The LE link is the phone's own.** It maps a device id to a `CBPeripheral`
  on the phone and is never sent.
- **Limits, as in M8.** No forward secrecy; whoever steals a stored pairing
  key can read recorded sessions of that pair.

## 8. Failure modes

| Case | What the Mac does | What the phone sees |
|---|---|---|
| Phone not paired with the Mac | no session | cannot connect; "pair the iPhone with the Mac first" |
| Mac or phone speaks version 1 only | version 1 session, no phone handoff | the negotiated version; "update the Mac app" |
| Device not connected on the Mac | `Failed(not holder)`; nothing changes | "not on the Mac" |
| Unknown device id | `Failed(unknown device)`; nothing changes | the list is out of date: read it again |
| Device call in flight | any request: `Failed(busy)` | "try again in a moment" |
| Device held off (on any session of the Mac) | a release: `Failed(busy)`; a take-back ends it and goes on | "try again in a moment" |
| Disconnect fails | `Failed(Bluetooth error)`; if the phone reported `got` meanwhile and the Mac found nothing to close, the request counts as moved | "the Mac could not let go" |
| Request id reused (while the first runs, or after it ended) | `Failed(busy)`; nothing is started; the first request's record keeps its end | "try again with a fresh request" |
| More requests than the Mac queues while it reads its devices | `Failed(busy)` at once for the rest | "try again in a moment" |
| The Mac forgot the phone | its hold-offs end (`Interrupted`); a new pairing starts clean | the old session is closed |
| A Mac-to-Mac handoff is started toward a phone | refused before any address is sent: `not paired` (push) or `not holder` (pull) | nothing arrives |
| Disconnect does not return in 8 s | `Failed(timed out)`; if it lands later, the device is reconnected and `BackOnMac` follows | failed, then corrected |
| Device comes back to the Mac | disconnected again, `KeptAway` (up to the cap) | nothing to do |
| Phone silent, link gone | the hold-off runs its window, then `HoldOffEnded` (lost with the link) | on return: the device's state from a fresh list |
| Phone reports on a newer session | `got: true`: the hold-off ends, the request is moved; `got: false`: the device is reconnected from that session, `BackOnMac` or `Nowhere` | as on the old session |
| Phone gives up | reconnect: `BackOnMac`, or `Nowhere` | "back on the Mac", or "connect them in System Settings > Bluetooth" |
| Another session's device call is running when the phone handoff needs one | the call waits for the claim; past its deadline it is reported as timed out and never runs | as a timed-out call |
| Take-back: device refuses the page | `Failed(Bluetooth error)` | "pick the Mac on the headphones, or switch them off and on" |
| Take-back: device not paired with the Mac | `Failed(not paired)` | "pair them with the Mac first" |
| Mac app is off, or the Mac is asleep | no session | the phone says the Mac is not reachable |
| Headphones are on neither after a give-up and a failed reconnect | `Nowhere` | said as it is |

## 9. Live-test questions

The steps and expected results are in
[reports/m8-phone-handoff-report.md](reports/m8-phone-handoff-report.md).
The open questions the run has to answer:

| # | Question |
|---|---|
| P1 | Do the headphones go to the iPhone after the Mac's `closeConnection`, and how long does it take? |
| P2 | Do they page the Mac again, and how often? Does the hold-off catch every attempt? |
| P3 | Does `openConnection` take them back from the iPhone (multipoint model, single-point model)? |
| P4 | Does the audio route on the Mac switch on its own after a take-back? |
| P5 | Which headphones accept LE transport bridging (layer 2), and how long does it take? |
| P6 | Does the route watch see the headphones, also when the app was in the background? |
| P7 | Does `AVRoutePickerView` list Bluetooth headphones, or is Settings the only one-tap way? |

## 10. What T3B added, and where it differs from this design

The steps and expected results of the live test are in
[reports/m8-phone-handoff-report.md](reports/m8-phone-handoff-report.md)
("With the iPhone").

### 10.1 What was built

1. **The iPhone as a peer.** `peer_link::net::Client`
   (`crates/peer-link/src/net/client.rs`): the client half of a session on
   a thread of its own, kept up like the Mac's node (`Supervisor`: dial,
   backoff, ping, drop), answering `DeviceWhere` and `Ping`. The pairing
   keys are in the iOS keychain (`peer_link::keychain`, feature
   `keychain`: the store the Mac uses, without IOBluetooth).
2. **The bindings**: `HandoffClient` in `crates/suite-ffi` (pair with the
   code, list, release, report, take back, forget, wake; events for
   `Devices`, `DeviceEvent`, the link's state and a request the Mac did
   not answer).
3. **The screen**: Settings › Devices › Bluetooth Devices in the Receiver
   (`HandoffView`, `HandoffModel`): the Mac's devices (audio first), Move
   to iPhone, Back on the Mac, the pairing flow, and the status of each
   request from the events and the route.
4. **The one-time LE link picker** (layer 2): `CoreBluetoothHeadphoneLink`
   behind `HeadphoneLinking`; the device id → peripheral link is kept in
   the app's defaults; the central manager is created when the picker or a
   move first needs it (iOS asks for Bluetooth access then).
5. **Route watching and the hint** (layer 3):
   `AudioSessionRouteWatcher` behind `AudioRouteWatching`;
   `RouteNameMatcher` decides whether the route is the device;
   `MoveCoordinator` (a pure struct) holds the state of a move and says
   what to do.
6. **The iPhone side of the live test** (T1 to T17 in the report), which
   has not been run.

### 10.2 Where the build differs from the design above

- **Finding the Mac is Swift's.** [Derived] The design let
  `discovery::Discovery` browse. That browse (`mdns-sd`) sends mDNS from
  raw multicast sockets, which iOS allows only with the multicast
  entitlement; `NWBrowser` goes through the system's Bonjour daemon and
  needs only the local network permission. Its results carry no address,
  so the app resolves each with `DNSServiceResolve` and
  `DNSServiceGetAddrInfo` and hands `HandoffFoundMac`s to the binding,
  which reads the TXT record with `parse_announcement`.
- **One Mac per phone.** [Derived] A pairing replaces the Mac paired
  before. The client, the screen and the LE links are simpler for it.
- **Requests go out one at a time.** [Derived, from section 5.4] The next
  request is sent once the Mac answered the last one's first answer
  (`Devices`, or the first `DeviceEvent`); a report never waits. The calls
  return once the request was written to a session, so the app knows
  whether it left. A list asked again while one waits is answered with
  that one's. A call that waits longer than its patience (53 s: a session
  to come up, and the requests ahead of it to be answered or to time out)
  takes its request back and fails with `TimedOut`: nothing is sent for
  it, so the app never reports a failure for a request that goes out
  after all.
- **Silence is not "heard".** [Derived] As on the Mac's node, only a
  message refreshes the link's liveness: the phone pings after 5 s of
  silence and drops the link after 15 s, then dials again. A dial that
  finishes after another session came up meanwhile (a pairing, or a
  session the app connected) is the older one and is closed.
- **An unanswered request is reported.** [Derived] The Mac gives no reply
  to a list it cannot serve (section 5.4), and a device call has its
  budget. The client waits 20 s for the first answer and then tells the
  app `Unanswered`; the request may still run on the Mac, and its events
  are delivered when they come.
- **The Mac says who it is before it refuses.** [Derived] A responder that
  does not know a peer sends its `Hello` before the `Abort(not paired)`,
  two lines in `connection.rs`. Without it the phone could not tell its
  own Mac (which forgot it: pair again) from another host that took the
  Mac's address (not reachable: keep trying). The `Hello` carries the id
  the Bonjour record publishes anyway. A refusing end sends its `Abort`,
  ends its side of the stream and reads what the other end still sends
  for up to half a second before it closes: a plain close with unread
  bytes turns into a reset on some systems (Windows), and the reset can
  discard the `Abort` (`Transport::close_after_last_record`). Should the
  `Abort` still be lost, a handshake that ends without a protocol error
  after our own Mac's `Hello` counts as that refusal; only one that timed
  out does not. The phone leaves "forgotten" when the Mac shows up at
  other addresses than the ones it refused at (the same ones gone and
  back do not count), and asks once more.
- **A move the phone heard nothing more about ends on the phone** 130 s
  after the Mac let go (four hold-off windows and a margin): the Mac's
  last word (window over, back on the Mac) can be lost with the link,
  and a report after the hold-off is ignored. A move still open then
  ends as "window over"; one the user gave up on, as "the Mac did not
  answer". A reconnect list that shows the device on the Mac ends a
  given-up move too. After any move or take-back the app reads the list
  again (the Mac sends it only when asked), and a final event that comes
  after a timed-out `Failed` replaces that status line.
- **A dial that fails after a newer session came up is ignored**: its
  refusal is older than that session (one that reached the Mac just
  before a pairing, say) and must not mark the new session forgotten.
- **The hint comes eight seconds after the Mac let go**, not after a fixed
  number of seconds after the tap, and only while the Mac keeps the device
  away. *Open Settings* opens the Settings app at the app's own page
  (`UIApplication.openSettingsURLString`); iOS has no public URL for the
  Bluetooth list. `AVRoutePickerView` is not used: Apple's documentation
  describes it as listing AirPlay devices and says nothing about Bluetooth
  headphones (P7 stays a live-test question).
- **What counts as "the headphones are here".** [Derived] A Bluetooth
  port (A2DP, HFP or LE) whose port name, or data source name, is the
  device's name exactly, ignoring case, blanks and punctuation. A generic
  port name ("Bluetooth Headset") is not the device: the move waits rather
  than reporting a guess.
- **The route before the release.** [Derived] If the headphones become the
  route before the Mac confirmed the release, the report waits for that
  confirmation (the Mac ignores a report for a request it did not accept).
- **Giving up.** [Derived] Before the Mac answered, the give-up is reported
  as soon as it does, and the LE link is not tried for that move. After
  the headphones are the route, there is nothing to give up. Once given
  up, the route is no longer acted on: the Mac's `BackOnMac` or `Nowhere`
  is what the screen says.
- **After a dropped link.** [Derived] When the app returns the client
  probes the link (`wake`), reads the route again, and reads the Mac's
  list. A move still waiting for its device ends as *back on the Mac* when
  that list shows the device connected there; otherwise it waits on (the
  hold-off may have ended, which the Mac cannot tell a new session).
- **One move at a time** in the app, and only while it is in the
  foreground: there is no background mode for the link.
- **An answer before the request.** [Derived] The Mac can refuse a request
  at once, and its event reaches the app on its own hop, possibly before
  the call that sent the request returns with the request's id. The model
  keeps such an answer until the operation exists, then applies it; the
  move does not stay "asking".
