//! Lookahead limiter: hard ceiling on crafted overshoots, smooth gain (not a clipper),
//! bit-exact pass-through below the threshold at the reported latency, release, threshold
//! changes while running and block-size independence.

mod common;

use common::*;
use dsp::{db_to_linear, Limiter, LimiterConfig, StereoProcessor};

fn limiter(threshold_db: f64) -> Limiter {
    Limiter::new(FS, LimiterConfig { threshold_db, ..LimiterConfig::default() }).unwrap()
}

/// Silence, a one-sample +12 dBFS spike, a sudden 1 kHz burst at +6 dBFS, a Nyquist square at
/// +3.5 dBFS on one channel, and full-band noise at +10 dBFS, separated by gaps.
fn overshoot_signal() -> Vec<f32> {
    let mut x = vec![0.0f32; 2 * 2_000];
    x.extend_from_slice(&[4.0, -0.5]);
    x.extend(std::iter::repeat_n(0.0, 2 * 3_000));
    x.extend(stereo_sine(1000.0, 1000.0, 2.0, FS, 4_800));
    x.extend(std::iter::repeat_n(0.0, 2 * 500));
    for n in 0..2_000 {
        x.extend_from_slice(&[if n % 2 == 0 { 1.5 } else { -1.5 }, 0.1]);
    }
    let mut rng = Lcg(7);
    for _ in 0..9_600 {
        x.push((3.16 * rng.next_bipolar()) as f32);
        x.push((3.16 * rng.next_bipolar()) as f32);
    }
    x.extend(std::iter::repeat_n(0.0, 2 * 12_000));
    x
}

/// Processes `signal` in blocks cycling through `blocks` frames each.
fn run_blocks(lim: &mut Limiter, signal: &[f32], blocks: &[usize]) -> Vec<f32> {
    let mut buf = signal.to_vec();
    let mut start = 0;
    for &b in blocks.iter().cycle() {
        if start >= buf.len() {
            break;
        }
        let end = (start + 2 * b).min(buf.len());
        lim.process(&mut buf[start..end]);
        start = end;
    }
    buf
}

#[test]
fn crafted_overshoot_never_exceeds_the_threshold() {
    for threshold_db in [0.0, -1.0, -6.0, -20.0] {
        let mut lim = limiter(threshold_db);
        let ceiling = lim.threshold_linear();
        assert_eq!(ceiling, db_to_linear(threshold_db) as f32);
        let signal = overshoot_signal();
        let out = run_blocks(&mut lim, &signal, &[1, 7, 512]);
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak <= ceiling, "threshold {threshold_db} dB: peak {peak} > {ceiling}");
        // The gain computer alone kept the ceiling: the rounding guard never had to act.
        assert_eq!(lim.overshoot_corrections(), 0);
        // It is limiting, not muting: the loud parts come out close to the ceiling.
        assert!(peak > 0.9 * ceiling, "threshold {threshold_db} dB: peak {peak}");
    }
}

#[test]
fn gain_is_smooth_stereo_linked_and_reaches_the_needed_value_on_time() {
    let mut lim = limiter(0.0);
    let w = lim.latency_frames() + 1;
    let signal = overshoot_signal();
    let mut gains = Vec::with_capacity(signal.len() / 2);
    let mut out = Vec::with_capacity(signal.len());
    for frame in signal.as_chunks::<2>().0 {
        let mut f = [frame[0], frame[1]];
        lim.process(&mut f);
        gains.push(lim.last_gain());
        out.extend_from_slice(&f);
    }
    // Not a clipper: the gain moves by at most 1/W per frame.
    let max_delta = gains.windows(2).map(|g| (g[1] - g[0]).abs()).fold(0.0, f64::max);
    assert!(max_delta <= 1.0 / w as f64 + 1e-12, "gain step {max_delta} > 1/{w}");
    // The 4.0 spike (input frame 2000) leaves the delay line at 2000 + latency with gain 1/4,
    // after a monotonic ramp down over the lookahead.
    let at = 2_000 + lim.latency_frames();
    assert_eq!(gains[at], 0.25);
    assert_eq!(out[2 * at], 1.0);
    assert!(gains[at - w + 1..=at].windows(2).all(|g| g[1] < g[0]));
    // Stereo-linked: both channels get the same gain (the image does not shift).
    for (n, (x, y)) in signal.as_chunks::<2>().0.iter().zip(out.as_chunks::<2>().0.iter().skip(lim.latency_frames())).enumerate() {
        let g = gains[n + lim.latency_frames()];
        assert_eq!(*y, [(f64::from(x[0]) * g) as f32, (f64::from(x[1]) * g) as f32], "frame {n}");
    }
}

#[test]
fn release_recovers_monotonically_to_unity() {
    let mut lim = limiter(-6.0);
    let mut burst = stereo_sine(500.0, 500.0, 1.0, FS, 4_800);
    lim.process(&mut burst);
    let release = LimiterConfig::default().release_s;
    let tail = (0.3 * FS) as usize;
    let mut gains = Vec::with_capacity(tail);
    for _ in 0..tail {
        let mut f = [0.0f32, 0.0];
        lim.process(&mut f);
        gains.push(lim.last_gain());
    }
    // Once the burst has left the delay line the gain only rises.
    let start = lim.latency_frames();
    assert!(gains[start..].windows(2).all(|g| g[1] >= g[0]));
    // Roughly one release time constant after that, about 63 % of the reduction has recovered
    // (the boxcar adds a delay of half the lookahead, hence the loose bound).
    let g0 = gains[start];
    let one_tau = gains[start + (release * FS) as usize];
    let recovered = (one_tau - g0) / (1.0 - g0);
    assert!((0.5..0.75).contains(&recovered), "{recovered}");
    assert!(*gains.last().unwrap() > 0.99);
}

#[test]
fn audio_below_the_threshold_passes_bit_exact_after_the_latency() {
    let mut lim = Limiter::new(FS, LimiterConfig::default()).unwrap();
    assert_eq!(lim.latency_frames(), 240);
    let input = stereo_sine(997.0, 61.0, 1.0, FS, 9_600);
    let out = run_blocks(&mut lim, &input, &[1, 7, 512]);
    let lat = 2 * lim.latency_frames();
    assert!(out[..lat].iter().all(|&s| s == 0.0));
    assert_eq!(&out[lat..], &input[..input.len() - lat]);
    assert_eq!(lim.last_gain(), 1.0);
}

#[test]
fn lowering_the_threshold_with_loud_audio_in_the_lookahead_still_holds_the_ceiling() {
    let mut lim = limiter(0.0);
    let signal = stereo_sine(300.0, 300.0, 0.95, FS, 9_600);
    let (head, tail) = signal.split_at(2 * 4_801);
    run_blocks(&mut lim, head, &[64]);
    lim.set_threshold_db(-12.0).unwrap();
    let ceiling = lim.threshold_linear();
    let out = run_blocks(&mut lim, tail, &[1, 7, 512]);
    assert!(out.iter().all(|s| s.abs() <= ceiling));
    // The audio already in the lookahead needed the guard; nothing after it did.
    let corrections = lim.overshoot_corrections();
    assert!(corrections > 0 && corrections <= lim.latency_frames() as u64, "{corrections}");
}

#[test]
fn output_does_not_depend_on_block_size() {
    let signal = overshoot_signal();
    let reference = run_blocks(&mut limiter(-3.0), &signal, &[1]);
    for blocks in [&[7][..], &[512], &[1, 7, 512], &[333, 2]] {
        assert_eq!(run_blocks(&mut limiter(-3.0), &signal, blocks), reference, "{blocks:?}");
    }
}

#[test]
fn zero_lookahead_has_no_latency_and_still_holds_the_ceiling() {
    let config = LimiterConfig { threshold_db: -2.0, lookahead_s: 0.0, release_s: 0.0 };
    let mut lim = Limiter::new(FS, config).unwrap();
    assert_eq!(lim.latency_frames(), 0);
    let ceiling = lim.threshold_linear();
    let out = run_blocks(&mut lim, &overshoot_signal(), &[5]);
    assert!(out.iter().all(|s| s.abs() <= ceiling));
}

#[test]
fn reset_restores_the_initial_state() {
    let mut lim = limiter(-6.0);
    let signal = overshoot_signal();
    let first = run_blocks(&mut lim, &signal, &[256]);
    lim.reset();
    assert_eq!(run_blocks(&mut lim, &signal, &[256]), first);
}

#[test]
fn invalid_configuration_is_rejected() {
    let ok = LimiterConfig::default();
    for bad in [
        LimiterConfig { threshold_db: f64::NAN, ..ok },
        LimiterConfig { threshold_db: f64::NEG_INFINITY, ..ok },
        LimiterConfig { threshold_db: 1e6, ..ok },
        LimiterConfig { lookahead_s: -0.001, ..ok },
        LimiterConfig { lookahead_s: 2.0, ..ok },
        LimiterConfig { release_s: f64::INFINITY, ..ok },
    ] {
        assert!(Limiter::new(FS, bad).is_err(), "{bad:?}");
    }
    assert!(Limiter::new(0.0, ok).is_err());
    let mut lim = Limiter::new(FS, ok).unwrap();
    assert!(lim.set_threshold_db(f64::NAN).is_err());
    assert_eq!(lim.threshold_linear(), 1.0);
    assert_eq!(lim.config(), ok);
}
