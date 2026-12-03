//! Realtime-safe rendering from a [`RenderSource`] into a device buffer.
//!
//! Pure code (no backend types), so it is tested on every target. The caller
//! owns a preallocated stereo scratch buffer; nothing here allocates.

use std::sync::atomic::Ordering;

use crate::{RenderSource, StreamCounters};

/// Frames of stereo scratch a backend should preallocate. Device buffers
/// larger than this are rendered in several chunks.
pub const SCRATCH_FRAMES: usize = 4096;

/// Fills `out` (interleaved, `channels` per frame) from the stereo `source`.
///
/// Mapping: 1 channel gets `(L + R) / 2`; 2 or more get `L`, `R` on the
/// first two channels and silence on the rest. Frames the source does not
/// supply are silence and are added to `counters.underrun_frames`. Also bumps
/// `callbacks`, `frames_played` and `last_callback_frames`.
///
/// `scratch` must hold at least 2 samples; [`SCRATCH_FRAMES`] * 2 is typical.
pub fn render_stereo<T: Copy, S: RenderSource + ?Sized>(
    out: &mut [T],
    channels: usize,
    source: &mut S,
    scratch: &mut [f32],
    counters: &StreamCounters,
    convert: impl Fn(f32) -> T,
) {
    counters.callbacks.fetch_add(1, Ordering::Relaxed);
    if channels == 0 {
        return;
    }
    let total_frames = out.len() / channels;
    let chunk_frames = (scratch.len() / 2).max(1);
    let silence = convert(0.0);
    let mut missing = 0usize;

    for frames in out[..total_frames * channels].chunks_mut(chunk_frames * channels) {
        let wanted_frames = frames.len() / channels;
        let got = source.render(&mut scratch[..wanted_frames * 2]).min(wanted_frames);

        for (i, frame) in frames.chunks_exact_mut(channels).enumerate() {
            if i < got {
                let l = scratch[2 * i];
                let r = scratch[2 * i + 1];
                if channels == 1 {
                    frame[0] = convert((l + r) * 0.5);
                } else {
                    frame[0] = convert(l);
                    frame[1] = convert(r);
                    for s in &mut frame[2..] {
                        *s = silence;
                    }
                }
            } else {
                for s in frame.iter_mut() {
                    *s = silence;
                }
            }
        }
        missing += wanted_frames - got;
    }
    // A trailing partial frame (never produced by real backends) is silenced.
    for s in &mut out[total_frames * channels..] {
        *s = silence;
    }

    counters.frames_played.fetch_add(total_frames as u64, Ordering::Relaxed);
    counters.last_callback_frames.store(total_frames as u64, Ordering::Relaxed);
    if missing > 0 {
        counters.underrun_frames.fetch_add(missing as u64, Ordering::Relaxed);
    }
}

/// Copies mono samples to every channel of interleaved `out` (`channels`
/// per frame): frame `i` of `out` gets `mono[i]`, for as many frames as
/// both hold; frames past `mono` are left as they are. The mic feeder's
/// device buffers (Swift `FeederIOContext.render`).
pub fn spread_mono(mono: &[f32], out: &mut [f32], channels: usize) {
    let channels = channels.max(1);
    for (frame, value) in out.chunks_exact_mut(channels).zip(mono) {
        frame.fill(*value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_is_copied_to_every_channel_of_the_frames_both_hold() {
        let mono = [0.1, 0.2, 0.3];
        let mut stereo = [9.0f32; 8];
        spread_mono(&mono, &mut stereo, 2);
        assert_eq!(stereo, [0.1, 0.1, 0.2, 0.2, 0.3, 0.3, 9.0, 9.0]);
        let mut single = [9.0f32; 2];
        spread_mono(&mono, &mut single, 1);
        assert_eq!(single, [0.1, 0.2]);
        // Zero channels count as one.
        let mut zero = [9.0f32; 1];
        spread_mono(&mono, &mut zero, 0);
        assert_eq!(zero, [0.1]);
    }
    use bridge_core::spsc::spsc_ring;

    fn run(channels: usize, frames: usize, ring_samples: &[f32], scratch_frames: usize) -> (Vec<f32>, StreamCounters) {
        let (mut tx, mut rx) = spsc_ring(1024);
        assert_eq!(tx.write(ring_samples), ring_samples.len());
        let counters = StreamCounters::default();
        let mut out = vec![9.0f32; frames * channels];
        let mut scratch = vec![0.0f32; scratch_frames * 2];
        render_stereo(&mut out, channels, &mut rx, &mut scratch, &counters, |x| x);
        (out, counters)
    }

    #[test]
    fn stereo_device_copies_frames() {
        let (out, c) = run(2, 2, &[0.1, 0.2, 0.3, 0.4], 64);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
        let s = c.snapshot();
        assert_eq!((s.callbacks, s.frames_played, s.underrun_frames), (1, 2, 0));
    }

    #[test]
    fn mono_device_averages_left_and_right() {
        let (out, _) = run(1, 2, &[0.2, 0.4, -1.0, 1.0], 64);
        assert!((out[0] - 0.3).abs() < 1e-6);
        assert_eq!(out[1], 0.0);
    }

    #[test]
    fn surround_device_gets_stereo_on_first_two_channels() {
        let (out, _) = run(6, 1, &[0.5, -0.5], 64);
        assert_eq!(out, vec![0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn missing_frames_are_silence_and_counted() {
        let (out, c) = run(2, 4, &[0.1, 0.2], 64);
        assert_eq!(out, vec![0.1, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let s = c.snapshot();
        assert_eq!((s.frames_played, s.underrun_frames), (4, 3));
    }

    #[test]
    fn odd_sample_left_in_ring_is_not_split() {
        let (out, c) = run(2, 2, &[0.1, 0.2, 0.3], 64);
        assert_eq!(out, vec![0.1, 0.2, 0.0, 0.0]);
        assert_eq!(c.snapshot().underrun_frames, 1);
    }

    #[test]
    fn large_buffer_is_rendered_in_chunks() {
        let samples: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let (out, c) = run(2, 10, &samples, 3);
        assert_eq!(out, samples);
        assert_eq!(c.snapshot().underrun_frames, 0);
    }

    /// A source that always fills everything (like the playout reader).
    struct Ramp(f32);

    impl RenderSource for Ramp {
        fn prepare(&mut self, _config: &crate::DeviceConfig) {}

        fn render(&mut self, out: &mut [f32]) -> usize {
            for s in out.iter_mut() {
                *s = self.0;
                self.0 += 1.0;
            }
            out.len() / 2
        }
    }

    #[test]
    fn full_source_is_pulled_once_per_chunk_without_underruns() {
        let counters = StreamCounters::default();
        let mut out = vec![0.0f32; 10 * 2];
        let mut scratch = vec![0.0f32; 4 * 2];
        let mut source = Ramp(0.0);
        render_stereo(&mut out, 2, &mut source, &mut scratch, &counters, |x| x);
        assert_eq!(out, (0..20).map(|i| i as f32).collect::<Vec<_>>());
        let s = counters.snapshot();
        assert_eq!((s.frames_played, s.underrun_frames), (10, 0));
        assert_eq!(counters.last_callback_frames.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn timing_window_is_taken_and_reset() {
        use std::time::Duration;
        let counters = StreamCounters::default();
        counters.record_timing(Duration::from_micros(300), None);
        counters.record_timing(Duration::from_micros(100), Some(Duration::from_millis(5)));
        let window = counters.take_timing();
        assert_eq!(window.max_render, Duration::from_micros(300));
        assert_eq!(window.max_gap, Duration::from_millis(5));
        assert_eq!(counters.take_timing(), crate::CallbackTiming::default());
        assert_eq!(counters.timing().max_gap, Duration::from_millis(5));
    }

    #[test]
    fn callback_gap_spans_a_restart_and_a_dead_stream() {
        use std::time::{Duration, Instant};
        let counters = StreamCounters::default();
        // After the lazily set epoch, so no instant saturates to it.
        let t0 = Instant::now() + Duration::from_secs(1);
        assert_eq!(counters.mark_callback_start(t0), None);
        assert_eq!(counters.mark_callback_start(t0 + Duration::from_millis(5)), Some(Duration::from_millis(5)));
        // The stream stops calling back: the sampler sees the silence so far.
        let window = counters.take_timing_at(t0 + Duration::from_millis(305));
        assert_eq!(window.max_gap, Duration::from_millis(300));
        // A new stream on the same counters (a restart) counts the whole stall.
        let gap = counters.mark_callback_start(t0 + Duration::from_millis(1305));
        assert_eq!(gap, Some(Duration::from_millis(1300)));
        counters.record_timing(Duration::from_micros(100), gap);
        let window = counters.take_timing_at(t0 + Duration::from_millis(1306));
        assert_eq!(window.max_gap, Duration::from_millis(1300));
        assert_eq!(counters.timing().max_gap, Duration::from_millis(1300));
    }

    #[test]
    fn bridge_virtual_devices_are_recognised() {
        assert!(crate::is_bridge_virtual_device("iPhone (Mac Audio Bridge)"));
        assert!(crate::is_bridge_virtual_device("iPhone Mic (Mac Audio Bridge)"));
        assert!(!crate::is_bridge_virtual_device("MacBook Pro Speakers"));
        assert!(crate::is_bridge_virtual_device("Mac Audio Bridge Mic Feed"));
        assert!(!crate::is_bridge_virtual_device("Background Music"));
        // The mic devices are never captured; the stream device may be.
        assert!(crate::is_bridge_mic_device("iPhone Mic (Mac Audio Bridge)"));
        assert!(crate::is_bridge_mic_device("Mac Audio Bridge Mic Feed"));
        assert!(!crate::is_bridge_mic_device("iPhone (Mac Audio Bridge)"));
        assert!(!crate::is_bridge_mic_device("MacBook Pro Microphone"));
        assert_eq!(crate::capture_refusal("MacBook Pro Microphone", true), None);
        assert_eq!(crate::capture_refusal("iPhone (Mac Audio Bridge)", false), None);
        let named = crate::capture_refusal("iPhone Mic (Mac Audio Bridge)", false).unwrap();
        assert!(named.starts_with("\"iPhone Mic (Mac Audio Bridge)\": it carries the phone's own microphone"), "{named}");
        let default = crate::capture_refusal("iPhone Mic (Mac Audio Bridge)", true).unwrap();
        assert!(default.starts_with("The default input is \"iPhone Mic"), "{default}");
    }

    #[test]
    fn converts_to_integer_samples() {
        let (mut tx, mut rx) = spsc_ring(16);
        tx.write(&[1.0, -1.0]);
        let counters = StreamCounters::default();
        let mut out = [0i16; 4];
        let mut scratch = [0.0f32; 8];
        render_stereo(&mut out, 2, &mut rx, &mut scratch, &counters, |x| (x * 32767.0) as i16);
        assert_eq!(out, [32767, -32767, 0, 0]);
    }
}
