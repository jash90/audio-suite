# Wire format and control protocol

This document is extracted from the Swift code of mac-audio-bridge at commit
`03b8216` (`Packages/BridgeCore/Sources/BridgeCore`: `AudioPacket.swift`,
`MicStream.swift`, `StreamProfile.swift`, `ControlProtocol.swift`,
`MediaControl.swift`, `ReceiverService.swift`, `OpusCodec.swift`) and from its tests.
Where the code and the original M2 plan disagree, the code wins. The
differences are listed in [Discrepancies](#discrepancies). That Swift code now
lives in this repository under `apple/mac-audio-bridge` (`03b8216` is
`3bf1f52` here).

The mac-audio-bridge history was rewritten on 2026-12-02 to remove private data; old SHAs map to new ones as `396835c` → `03b8216` and `7fa376c` → `6a854b2`.
It was then imported into this repository under `apple/mac-audio-bridge` with its full history, which rewrote the SHAs once more: `03b8216` → `3bf1f52`, `6a854b2` → `edf4ddb`. SHAs of mac-audio-bridge quoted in this repository are historical references to the standalone repository.

Rust status: **everything in this document is implemented in Rust.** The
wire formats (datagrams, keepalive, control payloads and framing) and the
quality and data-rate numbers are checked against Swift in both directions by
`scripts/compat-check.sh` (one fixture,
`crates/bridge-core/tests/fixtures/swift_golden.json`, coverage table in
section 8). The trust rule, receiver naming, TXT checks and the state machines
are covered by ported Swift unit tests only, not by golden data:

- `crates/bridge-core`: the audio format (section 1), the playback datagram
  and redundancy packer (section 2), the jitter buffer (section 7).
- `crates/bridge-proto` (M1): the quality ladders, stream encoding and data
  rate (section 2), the keepalive (section 3), the mic datagram and mic packer
  (section 4), the control protocol and frame decoder (section 5), the trust
  rule, receiver naming and TXT checks (sections 5 and 6), plus the pure
  state machines `ReceiverSelection`, `ReceiverLiveness`, `SourceArbiter`,
  `PathFailover` and the `tailscale status --json` parser. Sockets, Bonjour
  and the interface list (`InterfaceAddresses`) are platform code and are not
  in this crate.

All integers are big-endian.

## 1. Audio format

| Constant | Value | Source |
|---|---|---|
| Sample rate | 48 000 Hz, stereo, interleaved | `AudioFormat` |
| Slot (sequence unit) | 5 ms = 240 samples per channel | `AudioFormat.samplesPerFrame` |
| PCM16 frame | 960 B (240 × 2 ch × 2 B) | `AudioFormat.pcm16FrameBytes` |
| Max datagram | 1200 B | `AudioFormat.maxDatagramBytes` |
| Max Opus packet | 1275 B | `OpusSettings.maxPacketBytes` |

## 2. Playback datagram (`AudioDatagram`, version 6, Mac → receiver)

UDP. One datagram carries one or more frames: the newest frame (the
*reference*), optional older primaries, and redundant copies of earlier frames.

```
offset size field
   0    4  magic "MABA" = 0x4D414241
   4    1  version = 6
   5    1  codec: 0 = pcm16, 1 = opus
   6    1  bits 0-3 flags of the OLDEST primary (bit 0 = discontinuity)
           bits 4-6 primary count - 1 (1...8)
           bit  7   profile (0 = LAN, 1 = WAN)
   7    1  entry count (>= 1)
   8    4  reference sequence (wrapping, counts 5 ms slots)
  12    8  reference sampleTime (48 kHz samples)
  20    4  source tag (0 = untagged)
  24    …  entries:
             1  back offset k: entry is frame (sequence - k),
                sampleTime - k * 240
             2  bits 0-10  payload length (<= 2047)
                bits 11-12 reserved, must be 0 (decoder rejects otherwise)
                bits 13-14 log2(frame slots): 0 = 5 ms, 1 = 10 ms, 2 = 20 ms
                bit  15    low-rate copy (from the sender's second encoder)
             n  payload
```

- Offsets below the primary count are primaries, and larger ones are redundant
  copies. A datagram may carry copies only, such as PCM's delayed copy.
- Sequence numbers always count 5 ms slots. A 20 ms frame `s` covers slots
  `s..s+4`, so LAN↔WAN switches keep one sequence space.
- `sequence_is_after(a, b)` uses wrapping signed distance (RFC 1982 style).
- **Source tag** = FNV-1a 32-bit over the UTF-8 bytes of the *lowercased*
  source id. A result of 0 becomes 1, so 0 always means untagged
  (`SourceTag.make`). Checked against Swift for four ids, including `""`.

### Redundancy layouts (`RedundancyPacker`)

| Profile | Codec | Frames/datagram | Copies (back offsets) | Note |
|---|---|---|---|---|
| LAN | Opus 5 ms | 1 | 1, 2, 3, 4 | 192 kbit/s → 120 B frames → 639 B datagram |
| LAN | PCM16 | 1 | 3, sent as its own datagram | a primary and a copy do not fit in 1200 B |
| WAN | Opus 20 ms (4 slots) | 1 | 4, 8 as low-rate copies (24 kbit/s) | `StreamEncoding.wan` |

The packer flushes on codec change, discontinuity and profile switch. Golden
traces cover all three (`packerTraces` in the fixture).

### Quality ladders

- LAN (`StreamQuality`): `opus192` (default), `opus128`, `opus96`, `pcm`
  (1536 kbit/s).
- Internet (`InternetQuality`): `high` = Opus 128, `standard` = Opus 96
  (default), `saver` = Opus 64, `floor` = Opus 48. These use 20 ms frames and
  24 kbit/s copies.
- Opus encoder settings (`OpusEncoderBox`): libopus 1.5.2,
  `OPUS_APPLICATION_RESTRICTED_LOWDELAY`, hard CBR (VBR off), complexity 10,
  `SIGNAL_MUSIC`, `BANDWIDTH_FULLBAND`. A 5 ms frame is `bitrate / 1600`
  bytes, and the look-ahead is 120 samples.

## 3. Receiver keepalive (receiver → Mac)

Sent on the audio path every 20 ms on the LAN profile and every 200 ms on
WAN (`StreamProfile.keepaliveInterval`); it is the sender's liveness signal.

```
0  4  "MABK" = 4D 41 42 4B
4  1  flags: bit 0 = expensive path (cellular / hotspot → Mac uses WAN)
5 11  zero
```

Exactly 16 bytes starting with "MABK"; anything else is not a keepalive. The
decoder checks only the length and the magic: bytes 5–15 are not checked and
every bit of the flags byte is kept.

## 4. Mic datagram (`MicDatagram`, version 5, phone → Mac)

```
offset size field
   0    4  magic "MABA"
   4    1  version = 5
   5    1  stream id = 1
   6    1  codec
   7    1  bits 0-3 MicDatagramFlags, bits 4-6 primary count - 1, bit 7 profile
   8    4  reference sequence
  12    8  reference sampleTime (48 kHz)
  20    2  samples per frame = 480 (10 ms, mono)
  22    1  entry count
  23    1  reserved = 0
  24    …  entries: offset (1), length (2), payload
```

Opus voice runs at 40 kbit/s on LAN and 32 kbit/s on WAN (`MicFormat`). The
Mac separates the two directions by the version byte (6 vs 5), and
keepalives by size and magic.

Differences from the playback datagram:

- The entry length is a plain 16-bit field. It has no slot, reserved or
  low-rate bits, so a v5 decoder must not mask it.
- PCM16 mic payloads are mono little-endian, 960 B per 10 ms.
- `muted` is a datagram flag only. `packets()` passes on only the
  discontinuity, and only to the oldest primary.
- Decoding checks, in order: too short, magic, version, stream id (a wrong
  id is `malformedEntries`), codec, then entries. Samples per frame must be
  above 0 (it is not pinned to 480), and reserved byte 23 is not checked.
  Zero entries, repeated offsets, truncated entries and trailing bytes are
  rejected.
- Packer layout (`MicPacker`): LAN sends one frame with copies at offsets 1,
  2 and 3. WAN sends two frames per datagram with copies at offsets 2 to 5.
  Copies stop at the 1200 B limit.

## 5. Control protocol (TCP, phone → Mac and back)

**Framing:** a `u32` payload length (1…65 536), then a UTF-8 JSON envelope
`{"v": <int>, "type": "<name>", …fields}`.

**JSON encoding** (Swift `JSONEncoder` with `.sortedKeys` and nothing else).
Byte equality needs all of the following, and the Rust encoder matches every
message in the golden fixture byte for byte:

- Keys are sorted at every nesting level.
- The output is compact.
- A nil optional is left out, never written as `null`.
- `/` is escaped as `\/`. Non-ASCII text is written as raw UTF-8.
- Numbers use Swift's `description` with no trailing `.0`, so `volume` 1
  is `1` and 0.7 is `0.7`. `volume` is a 32-bit Float.
- `artwork` is padded standard base64.
- A non-finite float makes encoding fail. Swift then sends an empty payload,
  which the peer treats as a fatal zero-length frame.

- A frame that is too large, or has zero length, is fatal: close the
  connection.
- A malformed frame is skipped; the length prefix keeps the stream in step.
- A `v` outside `1...6` gives `versionMismatch`: tell the peer to update.
  `v` is read before the rest of the envelope, so the mismatch is reported
  even when the rest is invalid.
- When a fatal error is thrown, any payloads already completed in the same
  `append` call are lost too.
- The decoder enforces the gating as well. Under `v < 4`, `micState`,
  `micStart` and `micStop` are malformed. Under `v < 5`,
  `setInternetQuality` is malformed. `setVolume` rejects a non-finite value
  and clamps the rest to 0…1.

**Envelope version:** `v` is the version that **introduced the message**
(`ControlMessage.requiredVersion`), not the sender's newest version. Version-1
messages always go out as `v: 1`, so old Macs keep working.

| type | dir | v | fields |
|---|---|---|---|
| `hello` | phone→Mac | 1 | `hello`: {phoneID, phoneName, receiverService, tailnetAddresses?, network?, expensivePath?, protocolVersion? (v6)} |
| `connect` | phone→Mac | 1 | — |
| `disconnect` | phone→Mac | 1 | — |
| `release` | phone→Mac | 1 | `byName` (like disconnect, because another named Mac took the phone over) |
| `setVolume` | phone→Mac | 1 | `volume` (Float 0…1) |
| `setMuted` | phone→Mac | 1 | `muted` |
| `setQuality` | phone→Mac | 1 | `quality` (StreamQuality raw string) |
| `status` | Mac→phone | 1 | `status`: SourceStatus (on change and every 2 s) |
| `claim` | Mac→phone | 1 | — (the Mac's user picked our output; the phone makes this Mac active and releases the others) |
| `media` | phone→Mac | 2 | `media`: play / pause / togglePlayPause / nextTrack / previousTrack |
| `nowPlaying` | Mac→phone | 2 | `nowPlaying`: {title, artist?, album?, app?, isPlaying, duration?, elapsed?, artwork? (JPEG ≤ 24 KiB, or ≤ 40 KiB for a v6 phone off an expensive path; base64), canControl}; nothing playing = key absent (Swift never writes `null`, but accepts it) |
| `micState` | phone→Mac | 4 | `mic`: {armed, sending, muted, problem?} |
| `micStart` / `micStop` | Mac→phone | 4 | — |
| `setInternetQuality` | phone→Mac | 5 | `internetQuality`: high / standard / saver / floor |

**SourceStatus** fields:

- Always present: sourceID, name, sourceTag, driverInstalled, outputIsOurs,
  streamingToYou, audioPlaying, volume, muted, quality.
- Optional: streamingTo, outputDeviceName, usedBy, problem, protocolVersion
  (v2), tailnetAddresses, path (`local` / `tailscaleDirect` / `tailscaleRelay`
  / `tailscale` / `internet`), profile (0/1), qualityNote, sessionBytes,
  megabytesPerHour (v3), internetQuality (v5).

**Gating:**

- A phone sends `media` only to a Mac whose `status.protocolVersion` is at
  least 2, `micState` only if it is at least 4, and `setInternetQuality` only
  if it is at least 5.
- A Mac sends `micStart` / `micStop` only to a phone that has sent
  `micState`.
- A Mac sends artwork up to `NowPlayingInfo.largeArtworkBytes` (40 KiB) only
  to a phone whose `hello.protocolVersion` is at least 6
  (`ControlProtocol.largeArtworkVersion`) and whose `expensivePath` is not
  true; every other phone gets at most `maxArtworkBytes` (24 KiB). It also
  drops artwork from a `nowPlaying` frame that would exceed 64 KiB
  (`NowPlayingInfo.outgoing`). Receivers do not check the artwork size; only
  the 64 KiB frame limit is enforced.

**Trust:** `NetworkAddress.isTrustedForControl` accepts these addresses and
refuses everything else (`NetworkAddress.swift`):

- loopback: all of 127/8, and `::1`
- link-local: 169.254/16 and fe80::/10
- private LAN: RFC 1918, and every IPv6 unique-local address in fc00::/7.
  This includes fd7a:… addresses outside the Tailscale /48.
- tailnet: all of `100.64.0.0/10` (which carriers also use for CGNAT) and
  `fd7a:115c:a1e0::/48`

IPv4-mapped IPv6 (`::ffff:a.b.c.d`) is classified by its IPv4 part. Text
addresses may be bracketed and may carry a zone (`%en0`), which is dropped.
A host name is not an address and is refused. There is no authentication
beyond this rule. Where the Mac app enforces it is app code, outside
BridgeCore.

## 6. Discovery

| Service | Who advertises | Port | TXT |
|---|---|---|---|
| `_macaudiobridge._udp.local.` | receiver (phone) | UDP, tries 49000 first | `v=4` |
| `_macaudiosrc._tcp.local.` | sender (Mac), control listener | TCP, tries 49001 first | `v=2`, `id=<sourceID>` |

A missing TXT version is accepted (the TXT can arrive after the service). A
present one must match exactly.

Receiver names have the form `<device name> <suffix>`, at most 63 UTF-8
bytes:

- The suffix is persistent and has 4 characters from
  `23456789ABCDEFGHJKMNPQRSTUVWXYZ`.
- To fit, only the device name is shortened, by whole grapheme clusters.
- An empty or whitespace-only device name becomes `iPhone`. In Internet mode the phone connects to the Mac by tailnet
address on port 49001 without Bonjour.

### 6.1 Desktop sender (M3.1)

`suite send` adds nothing to the wire or control protocol. What it does
where the protocol leaves a choice:

- `id` is a UUID persisted in `<config dir>/audio-suite/sender.conf`; the
  datagram source tag is `source_tag(id)` (FNV-1a of the lowercased id) and
  equals `status.sourceTag`.
- The instance name is the computer name. When the daemon renames it on a
  conflict ("Name (2)", e.g. next to a running Mac Audio Bridge), the
  registered name is used in `status.name` too.
- The control listener tries 49001 and takes any free port when it is in
  use; Bonjour carries the real port. Internet-mode phones, which dial
  49001 directly, reach it only on 49001.
- Audio goes to the port of the phone's browsed `_macaudiobridge._udp`
  service (49000 until it resolves). The address: LAN before other before
  tailnet; within a kind the IP of the phone's control session first (it
  carries the scope of a link-local IPv6 address), then the browsed
  addresses, IPv4 first. It is chosen when streaming starts or the receiver
  changes and kept while keepalives arrive; a liveness timeout moves to the
  next address that has not timed out. A tailnet address is left once for a
  LAN one. Keepalives and mic datagrams from that address count as liveness.

## 7. Jitter buffer (behaviour the receiver must keep)

The Rust `JitterBuffer` reproduces Swift's playout decisions exactly. The
compatibility test replays about 27 500 insert/pop events from five seeded
network scenarios and compares every popped slot (sequence, payload,
recovered, part, skipped payload, low-rate flag, flags) and the final
counters. The scenarios cover jitter, 4–30 % loss, duplicates, 60–150 ms
holds, a discontinuity, 20 ms WAN frames with low-rate copies, and a run with
no redundancy where the loss horizon decides.

Each trace also checks every `JitterBufferConfig` field of the preset
(Doubles as bit patterns). Main parameters:

- 512 slots
- delay-percentile target: q 0.99 + 10 ms margin over a 10 s window, clamped
  to min 40 / max 80 ms
- overflow at 160 ms
- target-fall hold 5 s, step 1 s
- outage 1 s, settle 0.5 s
- latency-trim slack 20 ms over 0.5 s
- loss horizon = max redundancy offset + 2

`JitterLatencyMode` presets `low` / `balanced` / `safe` change the target
bounds and slack.

### 7.1 Desktop receiver playout (M2)

The desktop receiver (`suite receive`) plays the jitter buffer the way the iOS
receiver does (`AudioOutput.swift`: `PCMFrameReader` read in the render block
of an `AVAudioSourceNode`):

- The output device's callback pulls `PcmFrameReader` directly
  (`bridge-engine::pipeline::PlayoutRenderer`), so the buffer is popped at
  the device clock, one 5 ms slot per 5 ms of audio played, in bursts of one
  device buffer. There is no intermediate ring and no pump thread.
- Opus decoding and packet-loss concealment run in the callback, after
  `pop_into` has released the playout-state lock. The callback never takes
  the estimator lock.
- A device that does not run at 48 kHz gets the linear resampler in the
  callback. It reads exactly the 48 kHz frames one buffer needs and carries
  at most `ceil(rate / 48 kHz)` frames to the next callback (upsampling
  only).
- The device buffer is requested at 5 ms (`setPreferredIOBufferDuration(0.005)`
  on iOS), clamped to the device's range.
- End-to-end latency is reported with the iOS formula
  (`ReceiverModel.refreshStats`): buffer = (depth + partially played frame) ×
  5 ms, output = what the device adds after the callback (macOS: device buffer +
  device latency + safety offset from the callback timestamps; iOS:
  `outputLatency + ioBufferDuration`), total = buffer + output. The JSONL
  stats line carries them as `bufferMs`, `outputMs`, `ioBufferMs`, `carryMs`
  and `totalLatencyMs`.
- Gaps the device can play without counting a device underrun (the
  callback always fills its buffer) show elsewhere in the stats line:
  `deviceXruns` (backend-reported glitches), `maxCallbackGapMs` (measured
  across sink restarts and including the time since the last callback, so a
  stream that stopped calling back is visible), and `engineRestarts` with
  `lastRestart` / `lastRestartMs` (reason and stop + start time; the CLI also
  prints one `output: restart N (...)` line per restart). A hole shows in the
  jitter-buffer counters as `played` growing slower than `received`.
- A late or stalled callback leaves extra audio in the jitter buffer, and the
  latency trim (20 ms slack over 0.5 s) removes it. Nothing on the playout
  side ratchets latency up.
- The receiver never plays to Mac Audio Bridge's own virtual devices (names
  containing "Mac Audio Bridge", UIDs `dev.jash90.MacAudioBridge.*`). The
  Mac streams only while "iPhone (Mac Audio Bridge)" is its default output,
  so a receiver on the same Mac would loop the stream into the bridge.
  `--device` naming one is refused. While the default is one, the receiver
  keeps its current output (or picks built-in, then USB/Bluetooth outputs),
  and it follows the default again once it is a real device.

## 8. Compatibility guarantees and their limits

| Area | Check | Exactness |
|---|---|---|
| Datagram encode/decode | 7 Swift cases + 26 Rust-encoded datagrams decoded by Swift | byte-exact, both directions |
| Redundancy packer | 32-step Swift trace | byte-exact |
| Jitter buffer | 5 traces, ~27.5k events | decision-exact |
| Source tag | 4 ids | exact |
| Opus | 8 frames at 192 kbit/s: Rust encodes Swift's PCM, decodes Swift's packets | **bit-exact only on arm64 macOS** with the same Apple clang. libopus float code is not bit-reproducible across compilers or CPUs, so other targets check CBR size and decoded PCM within 1e-3. |

Since M1 the table also covers bridge-proto (the `proto` section of the
fixture, `crates/bridge-proto/tests/swift_proto_compat.rs` and `SwiftGolden
verify-proto`):

| Area | Check | Exactness |
|---|---|---|
| Control messages | 36 messages covering all 15 types, both directions, floats included | byte-exact |
| Control rejections | 11 invalid payloads | same error |
| Keepalive | 6 Swift cases + 3 Rust ones | exact |
| Mic packer + datagram | 4 Swift packer traces (22 datagrams) + 19 Rust datagrams decoded by Swift | byte-exact |
| Quality ladders, encodings, profile presets, mic jitter preset | every case and mode | exact (Doubles as bit patterns) |
| Data-rate estimate | 12 encodings × 2 profiles × 5 paths | bit-exact |
| Profile decision, path classification | all inputs | exact |

Since M2 the fixture also has a `playout` section: Swift `PCMFrameReader`
output on fixed PCM and Opus scenarios (LAN 5 ms, WAN 20 ms, loss and
reorder), replayed bit-exact by `crates/bridge-core/tests/swift_playout.rs`
(Swift → Rust only). `JitterBufferSimulationTests`, `RedundancyAndCrackleTests`,
`WANPlayoutTests`, `PCMFrameReaderTests` and `PlaybackWatchdogTests` are
ported as unit tests.

Not covered: `StreamFrameEncoder` (ported as test support only).

## Discrepancies

1. **Control protocol version is 6, not 3.** `ControlProtocol.version = 6`,
   `minimumVersion = 1`. Version 3 added the Internet-mode fields. Versions 4
   (mic), 5 (Internet quality ladder) and 6 (`hello.protocolVersion`, larger
   artwork; mac-audio-bridge `artwork-quality`) came later.
2. **Port 49001 is the control TCP port.** The receiver's UDP audio port is
   49000 (`ReceiverService.preferredPort`). Both are only first choices:
   Bonjour carries the real port.
3. **The receiver's TXT says `v=4`, but datagrams are version 6.**
   `ReceiverService.protocolVersion = "4"` (its comment still says "AudioDatagram
   v4"), and the TXT check is an exact match. The TXT value was not bumped
   with the v5/v6 datagram changes, so it no longer identifies the wire
   version. A new implementation must still advertise and accept `"4"` to
   interoperate. The real check is the datagram's version byte: decoders
   reject anything except 6 (playback) or 5 (mic).
