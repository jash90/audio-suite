# M7a report: dsp

Branch `m7a-dsp`, based on `487f7a6`. Code is at `5b36e80`; this report, `clean-room.md` and the
architecture table follow in one docs commit. Everything is local and not pushed. The crate is
clean-room; see [clean-room.md](../clean-room.md).

## Gates (on 5b36e80)
- `cargo test --workspace --no-fail-fast`: 337 passed, 0 failed (302 before M7a, +35 in `dsp`),
  plus the harness-less `no_alloc` binary, which passes.
  - Pre-existing flake, not caused by this change:
    `bridge-engine/tests/receiver_loopback.rs` `opus_stream_plays_through_the_pipeline_and_keepalives_return`
    fails intermittently at line 101 (`ring underruns`).
  - Observed: 2 failures in 5 workspace runs on this branch (both runs on 5b36e80 green), and 2 failures in 5 runs on the untouched
    baseline (`git stash`).
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings. MSRV 1.80 lints are active
  through `rust-version`.
- `scripts/check-targets.sh`: exit 0, 8 steps ok. Two steps are skipped as before: cpal for Linux
  (not a Linux host) and `bridge-opus` for iOS (no Xcode).
  - The Android step (`cargo test --workspace --no-run`) now also builds `dsp` and its test binaries,
    `no_alloc` included.
- Extra: `cargo check -p dsp --target T` passes for aarch64-apple-darwin, aarch64-apple-ios,
  aarch64-linux-android, x86_64-unknown-linux-gnu and x86_64-pc-windows-msvc.
  - `check-targets.sh` was not edited (scope limit), so its pure-crate list does not name `dsp` yet.
- Mutation checks (run by hand, then reverted):
  - Three wrong cookbook terms each failed 3–4 `biquad` tests: shelf `b1` cos factor,
    `2 sqrt(A) alpha`, `alpha = sin w0 / Q`.
  - An allocation injected into `GainStage::process` made `no_alloc` fail with 102400 counted
    allocations.

## API (`crates/dsp`, no dependencies, `#![forbid(unsafe_code)]`)
- `trait StereoProcessor { process(&mut self, &mut [f32]); reset(&mut self) }`
  - Audio is interleaved stereo (`CHANNELS = 2`). A trailing odd sample is left untouched.
  - Calls never allocate, lock or make syscalls. State is kept in `f64`.
- Biquads:
  - `FilterKind { Peaking, LowShelf, HighShelf, LowPass, HighPass }`.
  - `BiquadParams { kind, frequency_hz, q, gain_db }` (`Copy`). The default, a 0 dB peaking filter
    at 1 kHz with `Q = 1/sqrt(2)`, is a wire. `validate(fs)` checks it.
  - `Coefficients { b0, b1, b2, a1, a2 }` (`Copy`):
    - `from_params(&p, fs)`: cookbook formulas, normalised by `a0`;
    - `response(f, fs) -> (re, im)`, `magnitude`, `is_stable`, `IDENTITY`.
  - `q_from_bandwidth_octaves(bw)`, `q_from_shelf_slope(gain_db, S)`.
- `Equalizer`:
  - `new(fs, EqualizerConfig { smoothing_time_s = 0.010 })`;
  - `with_peaking_bands(fs, &centres, q, cfg)`, typically with `ISO_266_OCTAVE_CENTERS_HZ`;
  - `set_band(i, Option<BiquadParams>)`, `clear_bands`, `band`;
  - `current_coefficients`, `target_coefficients`, `is_settled`, `settle`, `magnitude(f)`.
  - `MAX_BANDS = 16`, held in a fixed array.
- `GainStage`:
  - `new(fs, gain_db, GainConfig { smoothing_time_s = 0.010 })`;
  - `set_gain_db` (`-inf` mutes), `set_gain_linear`, `current_gain`, `target_gain`, `is_settled`.
- `Limiter`:
  - `new(fs, LimiterConfig { threshold_db = 0.0, lookahead_s = 0.005, release_s = 0.050 })`;
  - `latency_frames`, `threshold_linear() -> f32`, `set_threshold_db`, `last_gain`,
    `overshoot_corrections`.
- `DspError`:
  - variants: invalid sample rate, frequency, Q, gain or time, and band index out of range;
  - a rejected setter changes nothing.
- `db_to_linear`, `linear_to_db`.

## Design decisions
- **Coefficient updates while running.**
  - Once per 32-frame sub-block, a one-pole step (tau 10 ms) moves toward the new setting.
    Coefficients are linearly interpolated per frame in between.
  - Same filter kind: the step is taken in parameter space (log f, log Q, dB), so every intermediate
    filter is a real cookbook filter.
  - Kind change, or LP/HP on or off: the step is taken in coefficient space.
  - Both paths form only convex combinations of stable sets, and the stability triangle is convex.
  - The first version interpolated only coefficients. The worst-case jump test showed 2.3x the
    steady-state slope because intermediate filters gained more than either endpoint, so parameter
    space became the default.
  - A setting changed back during a coefficient-space fade (for example a high pass turned off and on
    again 5 ms later) used to snap within one sub-block. Coefficient mode now drops the stale
    parameter position (`5b36e80`), and a test covers it.
- **Limiter.** Feed-forward, sample peak, stereo-linked:
  - envelope `e = min(g_req, release(e))`, then a sliding minimum over `W = lookahead + 1` frames,
    a boxcar over `W` frames, and a delay of `W - 1` frames;
  - the gain reaches `T/peak` exactly when the peak leaves the delay line and changes by at most
    `1/W` per frame;
  - a guard, `min(gain, T/peak_delayed)`, covers rounding and a threshold lowered while audio is in
    the lookahead;
  - the output never exceeds the `f32` threshold. The proof is in the `limiter.rs` module docs.
  - The `limiter.rs` tests found a sliding-minimum ring overflow during a rising envelope; it is
    fixed, and a unit test now compares the deque against brute force.

## Tests and tolerances (35 + `no_alloc`)
| File | Test | Checks | Tolerance |
|---|---|---|---|
| biquad.rs | coefficients_equal_the_analog_prototype_through_the_bilinear_transform | 5 kinds x f0 {40, 1k, 12k} x Q {0.3, 0.707, 2, 8} x gain {-15, +6} x fs {44.1k, 48k, 96k} x 60 freqs: `H(e^jw)` vs cookbook `H(s)` at `s = j tan(w/2)/tan(w0/2)` | complex error <= 1e-9 x max(\|H\|, 1e-3) |
| biquad.rs | closed_form_points | peak `\|H(f0)\|` = dBgain; shelves: DC/Nyquist asymptote = dBgain, midpoint = dBgain/2; LPF/HPF `\|H(f0)\|` = Q, DC/Nyquist 1 and 0; peak DC = Nyquist = 1 | 1e-9 relative; zeros < 1e-12 |
| biquad.rs | measured_sine_response_matches_the_transfer_function | 6 settled bands (incl. 40 Hz, Q 8, +12 dB) x 10 probes, 1 s settle + 1 s integer-cycle projection, both channels | < 0.01 dB (abs 1e-5 where \|H\| < 1e-3) |
| biquad.rs | measured_dc_and_nyquist_gain | constant and alternating input through each kind | 1e-5 abs |
| biquad.rs | boost_followed_by_equal_cut_is_a_wire | +10/-10 dB peak and shelves, 200 freqs | product within 1e-12 of 1 |
| biquad.rs | neutral_default_is_a_wire_and_stays_stable | default params: b == a | exact |
| biquad.rs | every_filter_on_a_parameter_grid_is_stable | 15000 parameter sets (f0 5 Hz–0.499 fs, Q 0.05–50, gain ±30 dB) | strict triangle |
| biquad.rs | q_helpers_follow_the_cookbook_relations, invalid_parameters_are_rejected | BW 1 -> sqrt(2), BW 2 -> 2/3, S 1 -> 1/sqrt(2); every error variant | 1e-12 |
| eq.rs | equalizer_without_bands_is_bit_exact | no bands = pass-through | exact |
| eq.rs | cascade_magnitude_is_the_product_of_the_bands_and_matches_measurement | 3 bands, measured vs `magnitude()` | < 0.01 dB |
| eq.rs | iso_octave_preset_has_ten_flat_bands | flat at 0 dB; 16 kHz at fs 22.05 kHz rejected; > 16 bands rejected | 1e-12 |
| eq.rs | worst_case_coefficient_jump_is_stable_and_has_no_step | 60 Hz Q 0.4 -24 dB -> 15 kHz Q 12 +24 dB mid-stream: every frame's coefficients stable; settled within 750 ms; max sample step <= 1.25x steady slope, while an instant swap reference steps 31x | as stated |
| eq.rs | kind_change_and_pass_filters_fade_through_stable_coefficients | peak -> LPF and HPF -> off: stable every frame, settled in 500 ms, slot freed | 0.01 dB |
| eq.rs | pass_filter_turned_back_on_mid_fade_does_not_jump | HPF off, then on again 5 ms later, with a 200 Hz tone: max step <= 1.25x the unfiltered slope; level still well above settled 5–10 ms after re-enable (fails without `5b36e80`) | as stated |
| eq.rs | band_turned_off_fades_out_then_passes_bit_exact, rejected_setter_changes_nothing, output_does_not_depend_on_block_size (1/7/32/512 with a mid-stream change), channels_are_filtered_independently, odd_trailing_sample_is_left_alone | | exact |
| gain.rs | smoothing_is_monotonic_without_overshoot_and_without_steps | 3 steps: monotonic, no overshoot, per-frame step <= first one-pole step, 63 % at tau, settled exactly | 1e-3 at tau; 1e-12 relative on steps |
| gain.rs | initial_gain_applies_immediately_and_exactly, retarget_mid_ramp_turns_around_smoothly, minus_infinity_mutes_and_zero_smoothing_jumps, invalid_values_are_rejected_and_change_nothing | | exact |
| limiter.rs | crafted_overshoot_never_exceeds_the_threshold | +12 dB spike, +6 dB burst, Nyquist square, +10 dB noise; thresholds 0/-1/-6/-20 dB; blocks 1/7/512 | strict `\|y\| <= threshold_f32`, no tolerance; guard never acts; peak > 0.9 x ceiling |
| limiter.rs | gain_is_smooth_stereo_linked_and_reaches_the_needed_value_on_time | gain step <= 1/W + 1e-12 per frame; spike leaves at exactly 1/4 gain after a monotonic ramp; L/R share the gain | exact output |
| limiter.rs | release_recovers_monotonically_to_unity | non-decreasing after the burst, 50–75 % recovered at one tau, > 0.99 at 300 ms | as stated |
| limiter.rs | audio_below_the_threshold_passes_bit_exact_after_the_latency | 0 dBFS sine: output = input delayed 240 frames | exact |
| limiter.rs | lowering_the_threshold_with_loud_audio_in_the_lookahead_still_holds_the_ceiling | 0 -> -12 dB mid-stream: ceiling held, guard used <= latency frames | strict |
| limiter.rs | output_does_not_depend_on_block_size, zero_lookahead_has_no_latency_and_still_holds_the_ceiling, reset_restores_the_initial_state, invalid_configuration_is_rejected | | exact |
| src/limiter.rs | sliding_min_matches_brute_force | W 1, 2, 3, 6, 32 over rising, falling and random runs | exact |
| no_alloc.rs | (main) | 400 blocks x 256 frames of EQ -> gain -> limiter, with setters between blocks, limiter engaged and EQ transitions in flight; the counter is shown to work first | 0 allocations |

Proptest is not in the workspace, so the property-style checks use deterministic grids and an LCG.

## Open points for M7b (per-application volume on PipeWire and Windows)
- **Cross-thread parameter handoff.** Setters take `&mut self`. The control thread needs to send
  `BiquadParams`, gain and threshold to the audio thread. All parameter types are `Copy`, so they
  fit the existing SPSC ring or a seqlock/atomic snapshot, which the processor applies at block
  start.
- **Per-application topology.**
  - One `GainStage` per captured stream: PipeWire node/stream, or a Windows process-loopback client
    (20348+).
  - Optionally an `Equalizer` per stream, and a `Limiter` on the mix bus after summing.
  - The limiter latency (`latency_frames`) must be reported to the sync/playout path, or set to 0
    lookahead where latency matters more than transparency.
- **Channel layouts.** Only interleaved stereo is supported. PipeWire streams can be mono or
  multichannel. Generalise `CHANNELS`, or add a mono/planar adapter.
- **Sample-rate changes.** Coefficients and the limiter buffers are built per sample rate. A device
  rate change means rebuilding outside the audio thread and swapping the processor in.
- **Non-finite input.** NaN or inf from an upstream stage would poison the biquad state. Add a cheap
  sanitiser at the chain input or a state reset on detection.
- **True peak.** The limiter works on sample peaks. If delivery to lossy codecs or DACs needs an
  inter-sample ceiling, add oversampled peak detection (ITU-R BS.1770 true-peak) as an option.
  Its threshold remains a parameter.
- **check-targets.sh.** Add `-p dsp` to the pure-crate loop. It was left out here because of the
  M7a scope limit.

## Commits
6eec85f (crate), 705ff8a (docs), 5b36e80 (EQ fade fix), and a final docs commit updating this report and clean-room.md
