# Wire format and control protocol

This document is extracted from the Swift code of mac-audio-bridge at commit
`7fa376c` (`Packages/BridgeCore/Sources/BridgeCore`: `AudioPacket.swift`,
`MicStream.swift`, `StreamProfile.swift`, `ControlProtocol.swift`,
`MediaControl.swift`, `ReceiverService.swift`, `OpusCodec.swift`) and from its tests.
Where the code and the original brief disagree, the code wins. The
differences are listed in [Discrepancies](#discrepancies).

Rust status:

- **Implemented** in `crates/bridge-core` and checked against Swift by
  `scripts/compat-check.sh`:
  - the audio format (section 1)
  - the playback datagram and redundancy packer (section 2)
  - the jitter buffer (section 7)
- **Specified here, not implemented in Rust yet:**
  - the quality ladders
  - the keepalive (section 3)
  - the mic datagram (section 4)
  - the control protocol (section 5)
  - discovery (section 6)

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

Sent on the audio path every 20 ms; it is the sender's liveness signal.

```
0  4  "MABK" = 4D 41 42 4B
4  1  flags: bit 0 = expensive path (cellular / hotspot → Mac uses WAN)
5 11  zero
```

Exactly 16 bytes. Anything else is not a keepalive.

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
keepalives by size and magic. **Not ported to Rust yet.**

## 5. Control protocol (TCP, phone → Mac and back)

**Framing:** a `u32` payload length (1…65 536), then a UTF-8 JSON envelope
`{"v": <int>, "type": "<name>", …fields}`. Keys are encoded sorted.

- A frame that is too large, or has zero length, is fatal: close the
  connection.
- A malformed frame is skipped; the length prefix keeps the stream in step.
- A `v` outside `1...5` gives `versionMismatch`: tell the peer to update.

**Envelope version:** `v` is the version that **introduced the message**
(`ControlMessage.requiredVersion`), not the sender's newest version. Version-1
messages always go out as `v: 1`, so old Macs keep working.

| type | dir | v | fields |
|---|---|---|---|
| `hello` | phone→Mac | 1 | `hello`: {phoneID, phoneName, receiverService, tailnetAddresses?, network?, expensivePath?} |
| `connect` | phone→Mac | 1 | — |
| `disconnect` | phone→Mac | 1 | — |
| `release` | phone→Mac | 1 | `byName` (like disconnect, because another named Mac took the phone over) |
| `setVolume` | phone→Mac | 1 | `volume` (Float 0…1) |
| `setMuted` | phone→Mac | 1 | `muted` |
| `setQuality` | phone→Mac | 1 | `quality` (StreamQuality raw string) |
| `status` | Mac→phone | 1 | `status`: SourceStatus (on change and every 2 s) |
| `claim` | Mac→phone | 1 | — (the Mac's user picked our output; the phone makes this Mac active and releases the others) |
| `media` | phone→Mac | 2 | `media`: play / pause / togglePlayPause / nextTrack / previousTrack |
| `nowPlaying` | Mac→phone | 2 | `nowPlaying`: {title, artist?, album?, app?, isPlaying, duration?, elapsed?, artwork? (JPEG ≤ 24 KiB, base64), canControl} or null |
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

**Trust:** the Mac accepts control connections only from loopback/link-local
or private LAN addresses, or from Tailscale CGNAT `100.64.0.0/10` and
`fd7a:115c:a1e0::/48` (`NetworkAddress.swift`). There is no authentication
beyond that.

## 6. Discovery

| Service | Who advertises | Port | TXT |
|---|---|---|---|
| `_macaudiobridge._udp.local.` | receiver (phone) | UDP, tries 49000 first | `v=4` |
| `_macaudiosrc._tcp.local.` | sender (Mac), control listener | TCP, tries 49001 first | `v=2`, `id=<sourceID>` |

A missing TXT version is accepted (the TXT can arrive after the service). A
present one must match exactly. Receiver names are the device name plus a
persistent 4-character suffix from `23456789ABCDEFGHJKMNPQRSTUVWXYZ`, at most
63 UTF-8 bytes. In Internet mode the phone connects to the Mac by tailnet
address on port 49001 without Bonjour.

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

## 8. Compatibility guarantees and their limits

| Area | Check | Exactness |
|---|---|---|
| Datagram encode/decode | 7 Swift cases + 26 Rust-encoded datagrams decoded by Swift | byte-exact, both directions |
| Redundancy packer | 32-step Swift trace | byte-exact |
| Jitter buffer | 5 traces, ~27.5k events | decision-exact |
| Source tag | 4 ids | exact |
| Opus | 8 frames at 192 kbit/s: Rust encodes Swift's PCM, decodes Swift's packets | **bit-exact only on arm64 macOS** with the same Apple clang. libopus float code is not bit-reproducible across compilers or CPUs, so other targets check CBR size and decoded PCM within 1e-3. |

Not covered: the control protocol, mic datagrams, keepalive (trivial),
`StreamFrameEncoder`, PCM resampling and the Swift `JitterBufferSimulationTests`
/ `RedundancyAndCrackleTests` (13 tests, not ported).

## Discrepancies

1. **Control protocol version is 5, not 3.** `ControlProtocol.version = 5`,
   `minimumVersion = 1`. Version 3 added the Internet-mode fields. Versions 4
   (mic) and 5 (Internet quality ladder) came later.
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
