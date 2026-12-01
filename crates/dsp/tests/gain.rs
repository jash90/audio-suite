//! Gain stage: immediate initial gain, monotonic smoothing without overshoot, mute, errors.

mod common;

use common::FS;
use dsp::{db_to_linear, DspError, GainConfig, GainStage, StereoProcessor};

/// Runs `frames` frames of a constant input one frame at a time and returns the gain applied
/// to each frame, checking that the output equals input times that gain.
fn trajectory(stage: &mut GainStage, frames: usize) -> Vec<f64> {
    let x = 0.5f32;
    (0..frames)
        .map(|_| {
            let mut f = [x, -x];
            stage.process(&mut f);
            let g = stage.current_gain();
            assert_eq!(f, [(0.5 * g) as f32, (-0.5 * g) as f32]);
            g
        })
        .collect()
}

#[test]
fn initial_gain_applies_immediately_and_exactly() {
    let mut stage = GainStage::new(FS, -6.0, GainConfig::default()).unwrap();
    assert!(stage.is_settled());
    let g = db_to_linear(-6.0);
    let mut buf = [0.25f32, -1.0, 0.75, 0.0];
    stage.process(&mut buf);
    assert_eq!(buf, [(0.25 * g) as f32, (-g) as f32, (0.75 * g) as f32, 0.0]);
}

#[test]
fn smoothing_is_monotonic_without_overshoot_and_without_steps() {
    let tau = GainConfig::default().smoothing_time_s;
    let k = 1.0 - (-1.0 / (tau * FS)).exp();
    for (from_db, to_db) in [(0.0, -40.0), (-40.0, 6.0), (-3.0, -3.5)] {
        let mut stage = GainStage::new(FS, from_db, GainConfig::default()).unwrap();
        stage.set_gain_db(to_db).unwrap();
        let (from, to) = (db_to_linear(from_db), db_to_linear(to_db));
        let g = trajectory(&mut stage, 24_000);
        let mut prev = from;
        for (n, &v) in g.iter().enumerate() {
            let delta = v - prev;
            // Monotonic toward the target, never past it.
            assert!(delta * (to - from) >= 0.0, "{from_db}->{to_db} frame {n}: not monotonic");
            assert!((v - from) * (to - from) <= (to - from).powi(2) * (1.0 + 1e-15), "overshoot at {n}");
            // No zipper: each per-frame step is at most the first one-pole step.
            assert!(delta.abs() <= (to - from).abs() * k * (1.0 + 1e-12), "step {delta} at {n}");
            prev = v;
        }
        // About 63 % after one time constant; settled exactly long before 500 ms.
        let after_tau = (g[(tau * FS) as usize - 1] - from) / (to - from);
        assert!((after_tau - (1.0 - (-1.0f64).exp())).abs() < 1e-3, "{after_tau}");
        assert!(stage.is_settled());
        assert_eq!(*g.last().unwrap(), to);
    }
}

#[test]
fn retarget_mid_ramp_turns_around_smoothly() {
    let mut stage = GainStage::new(FS, 0.0, GainConfig::default()).unwrap();
    stage.set_gain_db(-20.0).unwrap();
    let down = trajectory(&mut stage, 240);
    stage.set_gain_db(0.0).unwrap();
    let up = trajectory(&mut stage, 24_000);
    assert!(down.windows(2).all(|w| w[1] <= w[0]));
    assert!(up.windows(2).all(|w| w[1] >= w[0]));
    assert!(up[0] > *down.last().unwrap());
    assert_eq!(*up.last().unwrap(), 1.0);
}

#[test]
fn minus_infinity_mutes_and_zero_smoothing_jumps() {
    let mut stage = GainStage::new(FS, 0.0, GainConfig::default()).unwrap();
    stage.set_gain_db(f64::NEG_INFINITY).unwrap();
    assert_eq!(stage.target_gain(), 0.0);
    trajectory(&mut stage, 48_000);
    let mut buf = [0.9f32, -0.9];
    stage.process(&mut buf);
    assert_eq!(buf, [0.0, -0.0]);

    let mut instant = GainStage::new(FS, 0.0, GainConfig { smoothing_time_s: 0.0 }).unwrap();
    instant.set_gain_linear(0.5).unwrap();
    assert_eq!(trajectory(&mut instant, 1), vec![0.5]);
}

#[test]
fn invalid_values_are_rejected_and_change_nothing() {
    let mut stage = GainStage::new(FS, -3.0, GainConfig::default()).unwrap();
    let target = stage.target_gain();
    for db in [f64::NAN, f64::INFINITY, 1e6] {
        assert!(matches!(stage.set_gain_db(db), Err(DspError::InvalidGain(_))), "{db}");
    }
    for g in [-0.1, f64::NAN, f64::INFINITY] {
        assert!(stage.set_gain_linear(g).is_err(), "{g}");
    }
    assert_eq!(stage.target_gain(), target);
    assert!(GainStage::new(FS, 0.0, GainConfig { smoothing_time_s: f64::NAN }).is_err());
    assert!(GainStage::new(-1.0, 0.0, GainConfig::default()).is_err());
}
