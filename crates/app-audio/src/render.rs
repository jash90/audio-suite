//! The per-app render path, run inside the tap's IO callback: tap audio in, EQ, gain and
//! limiter, device channels out. Pure Rust over slices, so it is tested without Core Audio.
//!
//! Realtime rules: [`AppRenderer::render`] never allocates, locks or blocks. Every buffer is
//! allocated in [`AppRenderer::new`]; parameters arrive through the atomics of
//! [`TapChannel`]. `tests/no_alloc.rs` checks this with a counting allocator.

use crate::channel::TapChannel;
use crate::presets::{EqPreset, MAX_PRESET_BANDS};
use dsp::{
    linear_to_db, DspError, Equalizer, EqualizerConfig, GainConfig, GainStage, Limiter, LimiterConfig,
    StereoProcessor,
};
use std::sync::Arc;

/// Frames processed per inner block; longer callbacks are split into blocks of this size.
pub const MAX_BLOCK_FRAMES: usize = 1024;

/// The DSP chain of one tapped app.
pub struct AppRenderer {
    channel: Arc<TapChannel>,
    eq: Equalizer,
    gain: GainStage,
    limiter: Limiter,
    /// Interleaved stereo, [`MAX_BLOCK_FRAMES`] frames.
    scratch: Vec<f32>,
    applied_gain: f32,
    applied_preset: EqPreset,
    sample_rate: f64,
}

impl AppRenderer {
    /// A chain at `sample_rate` that starts at the channel's current settings (settled, so a
    /// muted app starts silent instead of fading out from full volume).
    pub fn new(sample_rate: f64, channel: Arc<TapChannel>) -> Result<Self, DspError> {
        let gain_now = channel.gain();
        let preset_now = channel.preset();
        let gain = GainStage::new(sample_rate, linear_to_db(f64::from(gain_now)), GainConfig::default())?;
        let mut eq = Equalizer::new(sample_rate, EqualizerConfig::default())?;
        apply_preset(&mut eq, preset_now);
        eq.settle();
        let limiter = Limiter::new(sample_rate, LimiterConfig::default())?;
        Ok(Self {
            channel,
            eq,
            gain,
            limiter,
            scratch: vec![0.0; MAX_BLOCK_FRAMES * 2],
            applied_gain: gain_now,
            applied_preset: preset_now,
            sample_rate,
        })
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Delay added by the limiter's lookahead, in frames.
    pub fn latency_frames(&self) -> usize {
        self.limiter.latency_frames()
    }

    /// Takes over parameter changes. Both stages smooth the move themselves (gain: one-pole,
    /// 10 ms; EQ: parameter-space fade, 10 ms), so a slider drag never clicks.
    fn apply_params(&mut self) {
        let gain = self.channel.gain();
        if gain != self.applied_gain && self.gain.set_gain_linear(f64::from(gain)).is_ok() {
            self.applied_gain = gain;
        }
        let preset = self.channel.preset();
        if preset != self.applied_preset {
            apply_preset(&mut self.eq, preset);
            self.applied_preset = preset;
        }
    }

    /// Renders `frames` frames. `input` is the tap's interleaved audio with its channel count
    /// (`None`, or too short: silence is read for the missing frames). For every block, `write`
    /// gets the frame offset and the processed interleaved stereo block.
    pub fn render<F: FnMut(usize, &[f32])>(&mut self, input: Option<(&[f32], usize)>, frames: usize, mut write: F) {
        self.apply_params();
        let output_enabled = self.channel.output_enabled();
        let mut nonzero = 0u64;
        let mut offset = 0;
        while offset < frames {
            let n = (frames - offset).min(MAX_BLOCK_FRAMES);
            let block = &mut self.scratch[..n * 2];
            let signal = read_input(input, offset, block);
            if signal {
                nonzero += n as u64;
            }
            self.eq.process(block);
            self.gain.process(block);
            self.limiter.process(block);
            if !output_enabled {
                block.fill(0.0);
            }
            write(offset, block);
            offset += n;
        }
        self.channel.record(frames as u64, nonzero);
    }
}

/// Sets the EQ to `preset`: its bands in the first slots, the rest off. A band invalid at
/// this sample rate stays off (no preset has one between 16 and 192 kHz).
fn apply_preset(eq: &mut Equalizer, preset: EqPreset) {
    let bands = preset.bands();
    for index in 0..MAX_PRESET_BANDS {
        if eq.set_band(index, bands.get(index).copied()).is_err() {
            let _ = eq.set_band(index, None);
        }
    }
}

/// Copies frames `offset..offset + block.len() / 2` of `input` into the stereo `block`
/// (mono is duplicated, channels past the second are dropped, missing frames are silence).
/// Returns whether any copied sample was non-zero.
fn read_input(input: Option<(&[f32], usize)>, offset: usize, block: &mut [f32]) -> bool {
    let mut signal = false;
    match input {
        Some((samples, channels)) if channels > 0 => {
            for (i, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let start = (offset + i) * channels;
                let (l, r) = match samples.get(start..start + channels) {
                    Some(src) if channels == 1 => (src[0], src[0]),
                    Some(src) => (src[0], src[1]),
                    None => (0.0, 0.0),
                };
                signal |= l != 0.0 || r != 0.0;
                frame[0] = l;
                frame[1] = r;
            }
        }
        _ => block.fill(0.0),
    }
    signal
}

/// Writes a processed stereo block into one output buffer of a device.
///
/// The device's channels are numbered across all its output buffers; this buffer holds
/// `buffer_channels` interleaved channels starting at device channel `first_channel`, out of
/// `total_channels`. Device channel 0 gets left, 1 gets right, the rest silence; a mono device
/// (one channel in total) gets `(L + R) / 2`. Frames `offset..` of the buffer are written; any
/// that do not fit are skipped.
pub fn write_output_buffer(
    stereo: &[f32],
    offset: usize,
    out: &mut [f32],
    buffer_channels: usize,
    first_channel: usize,
    total_channels: usize,
) {
    if buffer_channels == 0 {
        return;
    }
    for (i, frame) in stereo.as_chunks::<2>().0.iter().enumerate() {
        let start = (offset + i) * buffer_channels;
        let Some(dst) = out.get_mut(start..start + buffer_channels) else { break };
        for (c, sample) in dst.iter_mut().enumerate() {
            *sample = match (total_channels, first_channel + c) {
                (1, 0) => 0.5 * (frame[0] + frame[1]),
                (_, 0) => frame[0],
                (_, 1) => frame[1],
                _ => 0.0,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 48_000.0;

    fn renderer(gain: f32, preset: EqPreset) -> (AppRenderer, Arc<TapChannel>) {
        let channel = Arc::new(TapChannel::new(gain, preset, true));
        (AppRenderer::new(FS, Arc::clone(&channel)).unwrap(), channel)
    }

    /// Renders `input` (interleaved stereo) and returns the stereo output.
    fn run(r: &mut AppRenderer, input: &[f32]) -> Vec<f32> {
        let frames = input.len() / 2;
        let mut out = vec![f32::NAN; input.len()];
        r.render(Some((input, 2)), frames, |offset, block| write_output_buffer(block, offset, &mut out, 2, 0, 2));
        out
    }

    fn tone(frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let s = amplitude * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / FS as f32).sin();
                [s, s]
            })
            .collect()
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn unity_flat_passes_audio_through_after_the_limiter_delay() {
        let (mut r, _) = renderer(1.0, EqPreset::Flat);
        let input = tone(4800, 0.5);
        let out = run(&mut r, &input);
        let delay = r.latency_frames() * 2;
        for (o, i) in out[delay..].iter().zip(&input) {
            assert!((o - i).abs() < 1e-5);
        }
    }

    #[test]
    fn a_muted_app_starts_silent() {
        let (mut r, _) = renderer(0.0, EqPreset::Flat);
        assert_eq!(peak(&run(&mut r, &tone(2048, 0.9))), 0.0);
    }

    #[test]
    fn gain_changes_are_smoothed_not_stepped() {
        let (mut r, channel) = renderer(1.0, EqPreset::Flat);
        // DC input makes the gain trajectory visible sample by sample.
        let dc = vec![0.5f32; 2 * 4800];
        run(&mut r, &dc);
        channel.set_params(0.0, EqPreset::Flat);
        let out = run(&mut r, &dc);
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let biggest_step = left.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(biggest_step < 0.01, "a mute must fade, step was {biggest_step}");
        assert!(left.last().unwrap().abs() < 1e-4, "and reach silence within 100 ms");
    }

    #[test]
    fn preset_changes_take_effect_and_output_never_clips() {
        let (mut r, channel) = renderer(1.0, EqPreset::Flat);
        channel.set_params(1.0, EqPreset::BassBoost);
        // A loud 50 Hz tone: the +6 dB shelf would push it past full scale.
        let input: Vec<f32> = (0..48_000)
            .flat_map(|i| {
                let s = 0.9 * (2.0 * std::f32::consts::PI * 50.0 * i as f32 / FS as f32).sin();
                [s, s]
            })
            .collect();
        let out = run(&mut r, &input);
        assert!(peak(&out) <= 1.0, "the limiter holds full scale");
        assert!(peak(&out[48_000..]) > 0.95, "the boost is applied (limited at full scale)");
    }

    #[test]
    fn probing_writes_silence_but_still_counts_signal() {
        let channel = Arc::new(TapChannel::new(1.0, EqPreset::Flat, false));
        let mut r = AppRenderer::new(FS, Arc::clone(&channel)).unwrap();
        let out = run(&mut r, &tone(3000, 0.5));
        assert_eq!(peak(&out), 0.0);
        let stats = channel.stats();
        assert_eq!(stats.callbacks, 1);
        assert_eq!(stats.frames, 3000);
        assert!(stats.nonzero_frames > 0);
        run(&mut r, &vec![0.0; 600]);
        assert_eq!(channel.stats().nonzero_frames, stats.nonzero_frames, "digital silence is not signal");
    }

    #[test]
    fn long_callbacks_are_split_into_blocks() {
        let (mut r, _) = renderer(1.0, EqPreset::Flat);
        let frames = MAX_BLOCK_FRAMES * 2 + 100;
        let mut offsets = Vec::new();
        r.render(None, frames, |offset, block| offsets.push((offset, block.len() / 2)));
        assert_eq!(offsets, [(0, MAX_BLOCK_FRAMES), (MAX_BLOCK_FRAMES, MAX_BLOCK_FRAMES), (2 * MAX_BLOCK_FRAMES, 100)]);
    }

    #[test]
    fn mono_and_short_input_are_handled() {
        let mut block = vec![9.0f32; 8];
        assert!(read_input(Some((&[0.25, 0.5][..], 1)), 0, &mut block));
        assert_eq!(block, [0.25, 0.25, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
        let mut block = vec![9.0f32; 4];
        assert!(read_input(Some((&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0][..], 3)), 1, &mut block));
        assert_eq!(block, [4.0, 5.0, 0.0, 0.0], "channels past the second are dropped");
        assert!(!read_input(None, 0, &mut block));
        assert_eq!(block, [0.0; 4]);
        assert!(!read_input(Some((&[1.0][..], 0)), 0, &mut block));
    }

    #[test]
    fn output_layouts_map_left_right_and_silence() {
        let stereo = [0.2f32, 0.6, 0.4, 0.8];
        // One interleaved 4-channel buffer.
        let mut out = [9.0f32; 8];
        write_output_buffer(&stereo, 0, &mut out, 4, 0, 4);
        assert_eq!(out, [0.2, 0.6, 0.0, 0.0, 0.4, 0.8, 0.0, 0.0]);
        // Non-interleaved: one buffer per channel.
        let (mut left, mut right) = ([9.0f32; 2], [9.0f32; 2]);
        write_output_buffer(&stereo, 0, &mut left, 1, 0, 2);
        write_output_buffer(&stereo, 0, &mut right, 1, 1, 2);
        assert_eq!((left, right), ([0.2, 0.4], [0.6, 0.8]));
        // A mono device gets the mid signal.
        let mut mono = [9.0f32; 2];
        write_output_buffer(&stereo, 0, &mut mono, 1, 0, 1);
        assert!((mono[0] - 0.4).abs() < 1e-6 && (mono[1] - 0.6).abs() < 1e-6);
        // An offset past the end writes nothing and does not panic.
        let mut small = [9.0f32; 2];
        write_output_buffer(&stereo, 5, &mut small, 2, 0, 2);
        assert_eq!(small, [9.0, 9.0]);
        write_output_buffer(&stereo, 0, &mut small, 0, 0, 0);
    }
}
