# M2 report: desktop receiver

Branch `m2-desktop-receiver`, local, not pushed. Status: **gate open**. The
30-min Wi-Fi run below does not meet the brief's bar.

## Gates (on the report commit, clean tree)
- `cargo test --workspace`: 313 passed, 0 failed (302 at 487f7a6, the M2 closeout start)
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/compat-check.sh`: OK
- `scripts/check-targets.sh`: OK. On this Mac it skips cpal (ALSA) for Linux and `bridge-opus` for iOS (no Xcode). The Linux receiver was built and run separately in a container (below).

## What changed
- 2d95add: playout renders in the device callback like iOS. `PcmFrameReader` (Opus decode + PLC) and the resampler run in the cpal callback. The ring and the pump thread are gone. `AudioSink::start` takes a `RenderSource`; `AudioSource` keeps the SPSC ring for M3 capture.
  Opus decoding runs after `pop_into` has released the playout-state lock, and the callback never takes the estimator lock. A late callback leaves extra audio in the jitter buffer, and the existing trim removes it. Nothing ratchets the target up.
- Bridge device block: `--device "iPhone (Mac Audio Bridge)"` is refused (exit 1, message names the loop). While the bridge device is the system default, the receiver keeps its current output (else built-in, then USB/Bluetooth) and follows the default again once it is a real device.
- 487f7a6: Bonjour is re-queried every 10 s until a Mac is found.
- c756fcf: on ALSA the default output is compared by its enumerated name. The handle's name differed and caused a restart loop.
- This commit, both found in the live run:
  - Restarts were silent. The CLI now prints `output: restart N (<reason>) in X ms`, and the JSONL has `lastRestart` and `lastRestartMs`.
  - `maxCallbackGapMs` missed stalls. It was measured per stream, so a stream that stopped calling back and was then restarted never recorded the gap. The gap is now measured across restarts, and the stats sampler includes the time since the last callback. The new unit test is `callback_gap_spans_a_restart_and_a_dead_stream`.

## Live tests (2026-12-01)
Sender: Mac Audio Bridge (Mac menu app) on this MacBook, Wi-Fi `en0`, LAN quality opus96. Latency mode Balanced (the `suite receive` default; the Mac has no latency setting).
Source audio: a generated 36-min chord/noise track played with `afplay`. The default output was set to "iPhone (Mac Audio Bridge)" with a small CoreAudio tool, the same as picking it in the Sound menu.

The Mac was heavily loaded by other projects' builds and tests during both runs: load average 260–280 on 10 cores, 33 at the end.

### Run 1: macOS receiver on the same Mac (loopback), 3.6 min of audio
| | |
|---|---|
| device underrun frames / xruns / restarts | 0 / 0 / 0 |
| playback holes (`played` < 75 % of `received` in a second) | 0 |
| jitter-buffer underruns | 3 (22 concealed frames, 0 lost); inter-arrival gaps 61–106 ms from the loaded sender |
| jitter-buffer depth | p50 100 ms, max 150 ms (target max 120 ms) |
| device term (`outputMs`) | 8.0 ms (5 ms buffer + device latency) |
| total latency | p50 108 ms, p95 143 ms, max 158 ms |
| `maxPopUs` / `maxRenderMs` | max 36 µs / max 1.04 ms |

The control channel and UDP both go over loopback here, so this run says nothing about Wi-Fi.

### Run 2: Linux receiver over Wi-Fi, 30 min
This was the only receiver I could reach over Wi-Fi from this Mac: a container (`audio-pw` on linux-desktop) running Ubuntu with PipeWire, on a real HDA card. The Mac sends over Wi-Fi; linux-desktop is on the same LAN.
The brief scopes the M2 gate to a macOS receiver, so this run stands in for it and does not meet it.
In the container no audio thread runs realtime: `suite` and PipeWire's `pw-data-loop` are all SCHED_OTHER. From about +13 min linux-desktop was also running another project's test binaries and a qemu VM, with load rising from 7 to 39.

| | |
|---|---|
| device underrun frames | 0 (holds by construction: the callback always fills its buffer) |
| device xruns (ALSA) | 63: 1 in the first 15 min, 58 from 19:35 to 19:50 |
| PipeWire ERR on the receiver node | 54 at +15 min, 1517 at +30 min |
| restarts | 2, both after a ~1.3 s stall |
| playback holes | 4 seconds, ~2.6 s of audio missing in total: +290–291 s and +1792–1793 s |
| jitter-buffer underruns / lost | 2 (18 frames) / 0 |
| overflow drops | 468 frames, the refill after the two stalls |
| jitter-buffer depth | p50 50 ms, p95 170 ms, max 305 ms (after stalls); target max 115 ms |
| device term (`outputMs`) | mean 9.1 ms, max 10.3 ms; PipeWire graph quantum 128 frames, stream 240 frames (5 ms) |
| total latency | p50 58.6 ms, mean 81.2 ms, p95 178 ms, max 315 ms |
| `maxRenderMs` | p99 3.7 ms, max 6.6 ms |
| `maxPopUs` | p50 2 µs, p99 2.3 ms, max 3.3 ms; ≥0.5 ms in 13 of the first 655 s |
| inter-arrival gap | p99 93 ms, max 104 ms (similar to loopback run 1, so mostly sender-side) |

How the stalls looked:
- Callbacks kept their normal spacing (max gap 8–12 ms in the old metric), then `played` fell to 66–128 frames per second for 2 s while `received` stayed at 200. The supervisor then restarted the sink.
- The 2–3 ms render spikes just before each stall have 2 µs pops, so the time was not spent in the jitter-buffer lock.
- The restart reason was not logged by that binary (fixed in this commit), so I cannot say whether it was the watchdog or a default-name change.
- I did not tune the PipeWire quantum or chase the stall further: that is Linux bring-up, outside M2.

### Volume and quality changes (run 2)
- Volume changes 100 → 50 → 80 → 60 %, and quality opus96 → pcm (+10 min) → opus96 (+15 min).
- In the ±5 s around each change: 0 concealment, fade-outs, jitter-buffer underruns, losses, xruns or restarts. The codec followed per frame (60 ↔ 960-byte payloads).
- How the quality was changed: a small helper connected to the Mac's control port and sent `setQuality`, the message the iPhone menu sends. The Mac handles it in `SenderController.setQuality`, the same function its menu picker calls. No menu was clicked.
  A live `defaults write streamQuality` does nothing: the app reads it only at launch.
- In run 1 the same opus96 → pcm → opus96 switch (+76 s, +91 s) was also clean.

### Point 3: playing to the bridge device
- In run 1, with the default output "iPhone (Mac Audio Bridge)", the receiver stayed on "Głośniki (MacBook Pro)".
- `--device "iPhone (Mac Audio Bridge)"` exits 1 with the loop message.

### Point 4: receiver started before the Mac
- In run 1 the receiver started at 19:13:22 with Mac Audio Bridge quit. The app was launched at 19:14:10, and the control connection was up at 19:14:11.
- The browse delivered the new service at once, so this run did not need the 10 s re-query.

## Latency against iOS (Balanced)
- iOS numbers come from the code at mac-audio-bridge 7fa376c, not a measurement.
  - Jitter target: largest delay of the last 45 s + 10 ms, clamped to 30–300 ms (`JitterBuffer.swift`, `.balanced`).
  - Device term: `outputLatency + ioBufferDuration`, with a 5 ms buffer requested (`AudioOutput.swift`, `ReceiverModel.swift`).
- The Rust jitter buffer replays Swift's playout decisions bit-exact (`swift_playout.rs`). For the same packet arrivals, the jitter term is therefore equal by construction.
- The desktop device term is 8.0 ms on macOS and 9–10 ms on Linux, also from a requested 5 ms buffer.
- iOS's device term on a phone was not measured here, so "not higher than iOS" is shown for the jitter part only, and for the total only up to the device latency of each output.

## Gaps
- **The brief's gate has not been run.** It asks for a macOS receiver, 30 min, Wi-Fi, with you changing settings from the menu. On one Mac the receiver can only use loopback. Closing it needs a second Mac (or a Mac receiver with the sender elsewhere) and an unloaded machine.
- **Linux:** run for 30 min in a container without realtime scheduling. It had 2 stalls, about 2.6 s of audio missing, and 63 xruns. Under the same load the macOS receiver had none of these.
- **Windows:** `cargo check` with cpal for x86_64-pc-windows-msvc only. Never run.
- **iOS device latency:** not measured.

## Commits
2d95add, 9fbb18b, bf497b8, c756fcf, and the report commit.
