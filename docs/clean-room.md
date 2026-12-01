# Clean-room record

This file records how the clean-room parts of the suite were written: what
they contain, every source used, and which sources were deliberately not
consulted. Each milestone has its own section. Tags follow
[architecture.md](architecture.md): **[Certain]** read or run during the
work, **[Likely]** general knowledge recalled and not reopened,
**[Derived]** worked out here from first principles.

## M7a: `crates/dsp` (DSP core)

Source tags in this section:

- **[Certain]**: read or run in this session.
- **[Likely]**: from standard textbook knowledge, recalled and not reopened
  in this session. No code, tables or parameter values were taken from these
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
   - It was fetched in this session. It is the only document fetched from the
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

### Statement on forbidden sources

The following were **not** consulted while writing this crate, its tests or
this document:

- `docs/feature-matrix.md`;
- third-party source code of any audio or peripheral-handoff
  application, whatever its licence.

"Not consulted" means none of them was opened, read, grepped or searched.

What was seen incidentally:

- the filename `feature-matrix.md` in a directory listing of `docs/`;
- the link to it, with the tool abbreviations, on line 4 of
  `docs/architecture.md`;
- the pre-existing `dsp` row of the crate table in `docs/architecture.md`,
  which lists planned items.

No band count, frequency, Q, gain or limiter behaviour was taken from that
row. The ten ISO 266 octave centres come from the public standard, and the
band count is the caller's choice. No open web search was run. The only
network access was fetching the W3C note above.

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
