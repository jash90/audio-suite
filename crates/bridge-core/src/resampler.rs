//! Linear-interpolation sample-rate converter for one mono stream.
//!
//! Port of Swift `LinearResampler.swift`. Used by the phone's mic capture
//! (input rate → 48 kHz) and by a receiver whose output device does not run at
//! 48 kHz (48 kHz → device rate, one instance per channel: see
//! `with_output_rate`).

use crate::AudioFormat;

/// Converts a mono stream from the input hardware rate to 48 kHz (or to
/// `output_rate`) by linear interpolation. Stereo is two instances, one per
/// channel (deinterleave, resample, interleave).
///
/// Realtime: no allocation, no locks. Not thread-safe: one (render) thread.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearResampler {
    input_rate: f64,
    output_rate: f64,
    /// Input samples advanced per output sample.
    step: f64,
    /// Position of the next output sample, relative to `previous` (0 =
    /// exactly `previous`, 1 = the first new input sample).
    position: f64,
    previous: f32,
}

impl LinearResampler {
    /// A resampler from `input_rate` to 48 kHz.
    pub fn new(input_rate: f64) -> Self {
        Self::with_output_rate(input_rate, AudioFormat::SAMPLE_RATE)
    }

    /// A resampler from `input_rate` to `output_rate`, e.g. 48 kHz → 44.1 kHz
    /// for an output device that does not run at 48 kHz.
    pub fn with_output_rate(input_rate: f64, output_rate: f64) -> Self {
        Self {
            input_rate,
            output_rate,
            step: input_rate / output_rate,
            position: 1.0,
            previous: 0.0,
        }
    }

    pub fn input_rate(&self) -> f64 {
        self.input_rate
    }

    pub fn output_rate(&self) -> f64 {
        self.output_rate
    }

    pub fn is_passthrough(&self) -> bool {
        self.input_rate == self.output_rate
    }

    /// Most output samples `input_count` input samples can produce.
    pub fn max_output(&self, input_count: usize) -> usize {
        (input_count as f64 / self.step).ceil() as usize + 2
    }

    /// Fewest input samples after which `process` yields at least `outputs`
    /// samples (0 for 0). Lets a pull-driven caller read exactly what one
    /// output block needs; it may yield one more sample when upsampling
    /// (`step < 1`), so size the output with `max_output` and keep any
    /// surplus.
    pub fn input_needed(&self, outputs: usize) -> usize {
        if outputs == 0 {
            return 0;
        }
        if self.is_passthrough() {
            return outputs;
        }
        // Output j (0-based) reads input index floor(position + j × step),
        // which must exist: the last one needs index < input count.
        (self.position + (outputs - 1) as f64 * self.step).floor() as usize + 1
    }

    pub fn reset(&mut self, input_rate: Option<f64>) {
        if let Some(rate) = input_rate {
            self.input_rate = rate;
            self.step = rate / self.output_rate;
        }
        self.position = 1.0;
        self.previous = 0.0;
    }

    /// Converts `input`; returns the output samples written (at most
    /// `output.len()`, which should be `max_output(input.len())`).
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        let input_count = input.len();
        if input_count == 0 {
            return 0;
        }
        if self.is_passthrough() {
            let n = input_count.min(output.len());
            output[..n].copy_from_slice(&input[..n]);
            self.previous = input[input_count - 1];
            return n;
        }
        let mut written = 0;
        // `position` counts from `previous` (index -1 of this block).
        while written < output.len() {
            let index = self.position as usize; // 0 = previous, k = input[k - 1]
            if index >= input_count {
                break;
            }
            let fraction = (self.position - index as f64) as f32;
            let a = if index == 0 {
                self.previous
            } else {
                input[index - 1]
            };
            let b = input[index];
            output[written] = a + fraction * (b - a);
            written += 1;
            self.position += self.step;
        }
        self.position -= input_count as f64;
        self.previous = input[input_count - 1];
        written
    }
}

