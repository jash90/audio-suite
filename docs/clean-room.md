# Clean-room record

This file records how the clean-room parts of the suite were written: what
they contain, every source used, and which sources were deliberately not
consulted. Each milestone has its own section. Tags follow
[architecture.md](architecture.md): **[Certain]** read or run during the
work, **[Likely]** general knowledge recalled and not reopened,
**[Derived]** worked out here from first principles.

## M7a: `crates/dsp` (DSP core)

Source tags in this section:

- **[Certain]**: read or run while implementing the crate.
- **[Likely]**: from standard textbook knowledge, recalled and not reopened
  during implementation. No code, tables or parameter values were taken from these
  sources. The only numbers recalled from them are general facts, marked
  [Likely] where they appear: the ISO 266 octave centres, and the 20 Hz lower
  edge of the audible range used in the smoothing justification.
- **[Derived]**: worked out here from first principles. The reasoning is
  written down below and in the code comments.

### What was implemented

| Item | Where | Basis |
|---|---|---|
| Biquad coefficients: peaking, low shelf, high shelf, low pass, high pass (Q case), normalised by `a0` | `src/biquad.rs` `Coefficients::from_params` | RBJ cookbook, section 2 [Certain] |
| `Q` from bandwidth in octaves (analog prototype); shelf `Q` from shelf slope `S` | `q_from_bandwidth_octaves`, `q_from_shelf_slope` | RBJ cookbook, section 2, "FYI" relations [Certain] |
| Frequency response `H(e^jw)` and the stability check | `Coefficients::response`, `is_stable` | `z = e^jw` evaluation of a rational transfer function; second-order stability triangle `\|a2\| < 1`, `\|a1\| < 1 + a2` [Likely, textbook] |
| Direct Form 1 with `f64` state, plus subnormal flush below 1e-25 | `Df1State` | The cookbook names DF1 the most straightforward form and recommends a wide accumulator [Certain]. The flush threshold is [Derived]: about -500 dB, far below any audible level |
| Cascaded EQ: 16 fixed slots, smoothed updates (parameter space for the same kind, coefficient space otherwise) | `src/eq.rs` | Convexity of the stability triangle [Likely]. Smoothing scheme [Derived] |
| ISO 266 octave centres 31.5 Hz to 16 kHz as an optional band list | `ISO_266_OCTAVE_CENTERS_HZ` | ISO 266 preferred frequencies [Likely] |
| Gain stage with one-pole smoothing | `src/gain.rs` | First-order low-pass / exponential smoother [Likely]; default [Derived] |
| Stereo-linked lookahead peak limiter (instant-attack envelope with exponential release, sliding minimum and boxcar over the lookahead, rounding guard) | `src/limiter.rs` | Feed-forward gain computer with attack/release smoothing as a general concept [Likely]. The specific structure and its no-overshoot proof [Derived], written out in the module docs |
| Counting global allocator in a test | `tests/no_alloc.rs` | Rust `std::alloc::GlobalAlloc` documentation [Likely] |

### Sources

1. **Robert Bristow-Johnson, "Audio EQ Cookbook"**, W3C Working Group Note,
   08 June 2021, editor Raymond Toy. [Certain]
   - URL: <https://www.w3.org/TR/audio-eq-cookbook/>; this version:
     <https://www.w3.org/TR/2021/NOTE-audio-eq-cookbook-20210608/>.
   - It was fetched during implementation. It is the only document fetched from the
     web.
   - Parts of section 2 ("Biquad Filter Formulae") that were used:
     - the normalised transfer function and Direct Form 1;
     - the user parameters `Fs`, `f0`, `dBgain`, `Q`/`BW`/`S`;
     - the intermediate variables `A`, `w0`, `alpha` (Q case);
     - the BW–Q and S–Q relations;
     - the coefficient formulas for `LPF`, `HPF`, `peakingEQ`, `lowShelf`
       and `highShelf`, with their analog prototypes `H(s)`;
     - the "FYI" note on the bilinear transform substitution
       `s <- (1 / tan(w0/2)) * (1 - z^-1) / (1 + z^-1)`.
   - The tests use the analog prototypes together with this substitution as
     an independent reference (`tests/common/mod.rs`, `blt_reference`).
2. **Standard DSP textbook material** [Likely]:
   - Oppenheim and Schafer, *Discrete-Time Signal Processing*: frequency
     response of rational systems, direct-form structures and the bilinear
     transform.
   - The second-order stability triangle, which is standard in z-transform
     chapters such as Proakis and Manolakis, *Digital Signal Processing*.
   - These were used only for these general facts. No code, values or
     tables were taken from them.
3. **Giannoulis, Massberg and Reiss, "Digital Dynamic Range Compressor Design
   — A Tutorial and Analysis"**, J. Audio Eng. Soc. 60(6), 2012. [Likely]
   - Used for the general vocabulary: peak detector, attack and release
     smoothing, and the one-pole time-constant convention
     `coeff = exp(-1 / (tau * fs))`.
   - No parameter values come from it.
4. **ISO 266 (Acoustics: Preferred frequencies)**: the nominal octave
   centres 31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000 and 16000 Hz.
   [Likely]
5. **Rust standard library documentation**: `std::alloc::GlobalAlloc` and
   `System`. [Likely]
6. **This repository**: `docs/architecture.md` (crate table, core-crate
   rules), `docs/reports/m1-report.md` (report format), the workspace
   `Cargo.toml` and `scripts/check-targets.sh`. [Certain]

### Defaults and why they are neutral

Every tunable value is a parameter. The defaults are chosen so that the
processor either does nothing or adds the least it can.

| Parameter | Default | Justification |
|---|---|---|
| `BiquadParams` | peaking, 1 kHz, `Q = 1/sqrt(2)`, 0 dB | At 0 dB the cookbook gives `A = 1`, so the numerator equals the denominator and `H(z) = 1` for any `f0` and `Q` [Certain, follows from section 2]. `Q = 1/sqrt(2)` makes LPF/HPF maximally flat (Butterworth) [Likely] and equals shelf slope `S = 1`, which the cookbook describes as the steepest monotonic shelf [Certain] |
| `Equalizer::new` | no bands | Bit-exact pass-through (tested) |
| Band list for a graphic EQ | `ISO_266_OCTAVE_CENTERS_HZ`, optional | Public standard series [Likely]. The caller chooses how many bands and which centres. Centres at or above Nyquist are rejected, not silently dropped |
| Octave-band `Q` | `q_from_bandwidth_octaves(1.0)` = `sqrt(2)` | Cookbook BW–Q relation, analog prototype [Certain] |
| `MAX_BANDS` | 16 | A capacity, not an audio value. It holds the 10 octave bands plus shelves and pass filters, in a fixed array so that nothing allocates [Derived] |
| EQ and gain smoothing `tau` | 10 ms | A one-pole smoother has its -3 dB point at `1/(2 pi tau)` = 15.9 Hz. Parameter motion therefore stays below the 20 Hz lower edge of the audible range (no zipper noise), and a change is 99 % complete after `4.6 tau` = 46 ms [Derived; audible range Likely] |
| Limiter threshold | 0 dBFS (sample peak) | Acts only on samples that would exceed digital full scale and clip in a fixed-point conversion. Quieter audio passes bit-exactly (tested) [Derived] |
| Limiter lookahead (= attack ramp = latency) | 5 ms | The attack ramp lasts at least one full period of every frequency above 200 Hz, so it is not a step on those waveforms. The latency (240 frames at 48 kHz) stays small next to a network jitter buffer [Derived] |
| Limiter release `tau` | 50 ms | Gain recovery is band-limited to `1/(2 pi 0.05)` = 3.2 Hz, well below the audible range, and is 99 % complete after 230 ms [Derived] |

### Statement on sources

M7 is implemented only from public standards (listed above). No code, tables
or parameter values were taken from third-party source code of any audio or
peripheral-handoff application, whatever its licence.

The ten ISO 266 octave centres come from the public standard, and the band
count is the caller's choice. No open web search was run. The only network
access was fetching the W3C note above.

## M8: `crates/peer-link` (peer handoff)

Branch `m8-peer-link`, from `main` at `3d67947`.

### Rules followed

- Not opened, read, grepped or searched: `docs/feature-matrix.md`; any
  repository, code or documentation of other device-switching tools
  (including any GPL-licensed one); web searches for such code.
- One incidental contact, recorded for completeness: during orientation a
  `wc -l docs/*.md` printed the line count of `docs/feature-matrix.md`
  (154 lines). Nothing else of that file was shown. After that, `docs/` was
  not globbed or grepped recursively.
- No wire compatibility with any existing tool: `peer-link` is a new
  protocol (user decision).

### What was implemented and on what basis

| Item | Where | Basis |
|---|---|---|
| Frame layer (u32 BE length + payload) | reuses `bridge-proto::framing` | this repo [Certain] |
| Record layer: ChaCha20-Poly1305, per-direction key and IV, sequence-number nonce XOR IV | `src/session.rs` | RFC 8439 (AEAD); RFC 8446 section 5.3 (nonce construction) [Likely, recalled]; `chacha20poly1305` 0.10 crate API [Certain] |
| Key derivation for confirmation, pairing key, session keys | `src/pairing.rs`, `src/session.rs` | RFC 5869 HKDF [Likely, recalled]; `hkdf` 0.12 crate API [Certain] |
| Pairing PAKE | `src/pairing.rs` | SPAKE2, Abdalla and Pointcheval 2005, and RFC 9382 (key confirmation recommendation) [Likely, recalled]; `spake2` 0.4.0 crate source and README [Certain] |
| Constant-time MAC check | `src/pairing.rs` | `hmac` 0.12 `verify_slice` [Certain] |
| One-time code, single use, expiry | `src/pairing.rs` | [Derived] from the one-guess-per-run property the `spake2` README states |
| Handoff state machine, timeouts, rollback, tie-break | `src/handoff.rs` | [Derived], written out in `docs/m8-spec.md` section 6 |
| Device control trait and IOBluetooth adapter | `src/device.rs`, `src/macos/bluetooth.rs` | Apple IOBluetooth public headers as mirrored, with Apple's doc comments, in `objc2-io-bluetooth` 0.3.2 (`IOBluetoothDevice.rs`, `IOBluetoothDevicePair.rs`) [Certain] |
| Device kind from Class of Device major class | `src/device.rs` | Bluetooth SIG Assigned Numbers, Baseband (Class of Device) [Likely, recalled] |
| HID reconnect behaviour (reasoning only, no code) | `docs/m8-spec.md` 2.3 | Bluetooth SIG HID Profile 1.1, SDP attributes `HIDReconnectInitiate`, `HIDVirtualCable` [Likely, recalled] |
| Keychain store | `src/macos/keychain.rs` | Apple Security framework (generic password items) through `security-framework` 3.7.0 crate source (`passwords.rs`, `item.rs`) [Certain] |
| Bonjour advertise/browse | CLI over `discovery` crate | this repo [Certain]; RFC 6763 (DNS-SD) [Likely]; RFC 6335 15-character service name limit [Likely, recalled; name length counted] |

### Sources

1. `spake2` 0.4.0 (RustCrypto PAKEs), crate source and README, read from the
   local cargo registry. [Certain] The README claims compatibility with its
   author's Python implementation, does not claim RFC 9382 conformance, and
   warns that the crate has never been independently audited.
2. `objc2-io-bluetooth` 0.3.2, generated bindings with Apple's header doc
   comments for `IOBluetoothDevice` and `IOBluetoothDevicePair`. [Certain]
3. `security-framework` 3.7.0, `src/passwords.rs`, `src/item.rs`. [Certain]
4. `chacha20poly1305` 0.10, `hkdf` 0.12, `hmac` 0.12, `sha2` 0.10 crate
   APIs. [Certain]
5. Apple Support, "If you can't connect your Magic Keyboard, Magic Mouse or
   Magic Trackpad to your Mac" (<https://support.apple.com/en-us/102498>),
   and MacBook Air User Guide, "Connect accessories"
   (<https://support.apple.com/guide/macbook-air/connect-accessories-apdbd44531c5/mac>):
   switching a Magic accessory off and on; pairing it by connecting the
   cable and switching it on. Found with one web search limited to
   support.apple.com, then both pages fetched. [Certain]
6. RFC 8439, RFC 8446 section 5.3, RFC 5869, RFC 9382, RFC 6335, RFC 6763;
   Bluetooth SIG HID Profile 1.1 and Assigned Numbers. Recalled, not
   reopened. [Likely]
7. `objc2` 0.6.5 (`Retained::downcast`) and `objc2-foundation` 0.3.2
   (`NSArray::iter`, `NSString`) crate sources, for the binding glue.
   [Certain]
8. A Context7 (`ctx7`) library lookup for the `spake2` crate; it returned
   only unrelated Java libraries, and nothing was opened. [Certain]
9. This repository: `docs/architecture.md`; `docs/reports/m1-report.md`
   and `docs/reports/m2-report.md` (report format); the first 40 lines of
   `docs/clean-room.md` on branch `m7a-dsp` (file format, to keep this file
   mergeable); `crates/bridge-proto/src/framing.rs` and `control.rs`
   (frame limits); `crates/discovery`; `apps/cli`. `docs/protocol.md` was
   not read (only its line count was printed). [Certain]

## M7b macOS: `crates/app-audio` (per-app volume and EQ)

Tags as in the M7a section.

### Rules followed

- Not opened, read, grepped or searched: `docs/feature-matrix.md`; any
  source, binary or documentation of FineTune, magic-switch or any
  GPL-licensed audio project; no web searches and no web pages at all.
- One incidental contact, recorded for completeness: during orientation a
  recursive `grep` over `*.md` files from the repository root also read
  `docs/feature-matrix.md`. Its matching lines were dropped by a
  `grep -v feature-matrix` in the same pipeline, so nothing of that file was
  shown. After that, searches named directories or excluded the file.
- `apple/mac-audio-bridge/docs/research/process-tap.md` cites an outside
  project. Only the lines of that file matching an orientation `grep` were
  shown; the file was not opened and the outside reference was not followed.

### What was implemented and on what basis

| Item | Where | Basis |
|---|---|---|
| Process list: process objects, PID, bundle id, is-running-output, output devices | `src/macos/mod.rs` | `AudioHardware.h`: `kAudioHardwarePropertyProcessObjectList`, `kAudioProcessProperty*` [Certain] |
| Display name from the outermost `*.app` of the executable path | `src/model.rs` | `proc_pidpath` from `libc` [Certain]; bundle layout `X.app/Contents/...` [Likely] |
| Process tap: stereo mixdown of the app's process objects, private, mute behaviour | `src/macos/tap.rs` | `CATapDescription.h` (`initStereoMixdownOfProcesses:`, `privateTap`, `muteBehavior`, `CATapMuteBehavior`), `AudioHardwareTapping.h` [Certain] |
| Mute behaviour changed on a live tap | `CoreAudioTap::set_mute_original` | `AudioHardware.h`, `kAudioTapPropertyDescription`: "can be used to modify and set the description of an existing tap" [Certain] |
| Private aggregate device: output device as main sub-device plus the tap with drift compensation | `src/macos/tap.rs` | `AudioHardware.h` aggregate keys and the `kAudioAggregateDeviceIsPrivateKey` note ("private to the process that created it ... not persistent across launches") [Certain]; the repo's own `DeviceAudioTap.swift` (composition and teardown order) [Certain] |
| Outputs with input streams of their own are refused before any tap is created | `model::input_refusal`, the mixer's `reconcile`, `CoreAudioTap::create` | `AudioHardware.h`, `kAudioDevicePropertyStreams` (input scope, read on the output device) [Certain]; the reason (no documented way to tell the tap's stream in the aggregate) and the order (check before the tap, which may mute the app at creation) [Derived] |
| Mute switch verified by reading the description back | `applied_mute_behavior` | `CATapDescription.h` (`isMuted` getter), `AudioHardware.h` `kAudioTapPropertyDescription` [Certain] |
| IO callback, teardown order, `AudioDeviceStop` before freeing the context | `src/macos/tap.rs` | `AudioHardware.h` (`AudioDeviceCreateIOProcID`, `AudioDeviceStop`, `AudioDeviceDestroyIOProcID`) [Certain]; that `AudioDeviceStop` from a non-IO thread returns after the callback has finished [Likely] |
| NSDictionary passed as CFDictionary | `src/macos/tap.rs` | toll-free bridging [Likely]; the same pattern in cpal 0.18.2 `loopback.rs` [Certain] |
| Mixer state machine: lazy taps, IO only while playing, permission probe, watchdog, retry | `src/mixer.rs` | [Derived], written out in the module docs |
| Realtime chain EQ, gain, limiter; lock-free parameters | `src/render.rs`, `src/channel.rs` | `crates/dsp` (M7a) [Certain]; atomics [Likely] |
| Output channel mapping (L, R, rest silent; mono = (L+R)/2) | `write_output_buffer` | [Derived] |
| EQ presets | `src/presets.rs` | Filter shapes from the RBJ cookbook via `crates/dsp` [Certain]. The frequencies, gains and Q values were chosen for this project as round numbers [Derived]; none were taken from another product |
| Volume taper `gain = volume²` | `src/settings.rs` | [Derived] |
| No allocation in the render path | `tests/no_alloc.rs` | the counting-allocator pattern of `crates/dsp/tests/no_alloc.rs` [Certain] |

### Sources

1. Apple MacOSX SDK headers shipped with Xcode, `CoreAudio.framework`:
   `CATapDescription.h`, `AudioHardwareTapping.h`, `AudioHardware.h`. Read
   locally. [Certain]
2. `objc2-core-audio` 0.3.2 and `objc2-core-audio-types` 0.3.2, the
   generated bindings of those headers with Apple's doc comments;
   `objc2-foundation` 0.3.2 (`NSDictionary::from_slices`, `NSNumber::new_*`,
   `NSUUID`), `objc2-core-foundation` 0.3.2 (`CFRetained::from_raw`,
   `CFString`), `objc2` 0.6, `libc` 0.2 (`proc_pidpath`). Read from the local
   cargo registry. [Certain]
3. cpal 0.18.2 (Apache-2.0), `src/host/coreaudio/macos/loopback.rs`: how the
   sender's loopback capture is set up (device-bound tap, unmuted, empty
   exclusion list, private aggregate) and how it bridges the composition
   dictionary. Read from the local cargo registry. [Certain]
4. RBJ "Audio EQ Cookbook" through `crates/dsp`; not reopened. [Certain]
5. This repository: `crates/dsp`, `crates/audio-io/src/cpal_backend.rs`,
   `crates/bt-idle/src/lib.rs` (the macOS idle detector watches "running
   somewhere"), `apps/desktop`, `apps/desktop-core`,
   `apple/mac-audio-bridge/docs/virtual-device.md`,
   `apple/mac-audio-bridge/Apps/Sender-macOS/Capture/DeviceAudioTap.swift`,
   earlier sections of this file and `docs/reports/m7a-report.md`. [Certain]

## M8.2: `peer-link` node and the tray "Devices" tab

Branch `m8-2-peer-link`, from `main` at `254de7a`.

### Rules followed

- Not opened, read, grepped or searched: `docs/feature-matrix.md`; any
  source, app or documentation of other device-switching tools (including
  any GPL-licensed project); no web searches at all. A `ls docs` during
  orientation listed the file name `feature-matrix.md`; nothing of its
  content was shown. Recursive searches were limited to `crates/`, `apps/`
  and `scripts/`; in `docs/`, only named files were read or grepped
  (`m8-spec.md`, `reports/m8-1-report.md`, `architecture.md`,
  `clean-room.md`).
- One incidental contact, recorded for completeness: a `grep -rn … .` over
  the repository root was typed once; the shell rejected the command
  (a glob in `--include` matched nothing) before grep ran, so nothing was
  searched or shown.
- The protocol is unchanged (version 1, no new messages); everything new is
  local behaviour of one computer.

### What was implemented and on what basis

| Item | Where | Basis |
|---|---|---|
| Reconnecting sessions: who dials, backoff, ping and dead-link timeout, crossing-session rule | `crates/peer-link/src/supervisor.rs` | [Derived], written out in `docs/m8-spec.md` section 6.1; exponential backoff and keepalive are general practice [Likely] |
| Pairing window shared across accepted connections | `crates/peer-link/src/pairing.rs` | [Derived] from the single-use rule of `docs/m8-spec.md` section 5.1 |
| Transports (TCP, in-memory pair), `Link`, `Runner`, CLI flows (moved from `apps/cli`) | `crates/peer-link/src/net/` | Rust `std::net`, `std::sync::mpsc` documentation [Certain]; this repo's M8.1 CLI code [Certain] |
| Long-lived node, one handoff per device per computer | `crates/peer-link/src/net/node.rs`, `claims.rs` | [Derived], `docs/m8-spec.md` sections 6.1 and 6.2 |
| "Devices" tab: state, Bonjour advertise/browse, view | `apps/desktop-core/src/handoff.rs`, `apps/desktop/src/peers.rs`, `apps/desktop/ui/peers.*` | this repo (`discovery` crate, existing tray app and UI patterns) [Certain]; Tauri 2 commands and managed state as already used in `apps/desktop/src/main.rs` [Certain] |
| `NSBonjourServices` entry, `NSBluetoothAlwaysUsageDescription` | `apps/desktop/Info.plist` | Apple Information Property List keys [Likely, recalled; the Bonjour key was already in use in this file] |

### Sources

1. This repository: `docs/m8-spec.md`, `docs/reports/m8-1-report.md`,
   `docs/architecture.md`, `docs/clean-room.md`; `crates/peer-link`,
   `crates/discovery`, `apps/cli`, `apps/desktop`, `apps/desktop-core`,
   `scripts/`. [Certain]
2. Rust standard library (`std::net::TcpStream`/`TcpListener`,
   `std::sync::mpsc`, `std::sync::Mutex`), recalled. [Likely]
3. Apple Information Property List keys `NSBluetoothAlwaysUsageDescription`
   and `NSBonjourServices`, recalled, not reopened. [Likely]
