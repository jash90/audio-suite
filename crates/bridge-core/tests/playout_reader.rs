//! Port of Swift `PCMFrameReaderTests.swift` (scripted playout slots through
//! the reader, no jitter buffer).

use bridge_core::sim::{floats, max_step, pcm16_payload, rms, sine_max_step, SLOT_SAMPLES};
use bridge_core::{
    AudioCodec, AudioFormat, AudioPacketFlags, ConcealmentStats, PcmFrameReader, PlayoutFrame, PlayoutSlot,
};

fn sine_slot(slot: usize, frequency: f64) -> Vec<i16> {
    bridge_core::sim::sine_slot(slot, frequency, 0.5)
}

/// Scripted playout slots for a reader under test.
#[derive(Clone)]
enum Scripted {
    Frame { sequence: u32, samples: Vec<i16>, skipped: Option<Vec<i16>>, has_skipped: bool },
    Lost,
    Underrun,
    Buffering,
}

fn frame(sequence: usize, samples: Vec<i16>) -> Scripted {
    Scripted::Frame { sequence: sequence as u32, samples, skipped: None, has_skipped: false }
}

/// Serves scripted slots like the jitter buffer's `pop_into`, then
/// `Buffering` forever.
fn scripted_source(slots: Vec<Scripted>) -> impl FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot {
    let mut index = 0;
    move |payload: &mut [u8], skipped: &mut [u8]| {
        let Some(slot) = slots.get(index) else { return PlayoutSlot::Buffering };
        index += 1;
        match slot {
            Scripted::Frame { sequence, samples, skipped: skipped_samples, has_skipped } => {
                let bytes = pcm16_payload(samples);
                payload[..bytes.len()].copy_from_slice(&bytes);
                let mut skipped_count = 0;
                if let Some(skipped_samples) = skipped_samples {
                    let skipped_bytes = pcm16_payload(skipped_samples);
                    skipped[..skipped_bytes.len()].copy_from_slice(&skipped_bytes);
                    skipped_count = skipped_bytes.len();
                }
                PlayoutSlot::Frame(PlayoutFrame {
                    sequence: *sequence,
                    sample_time: *sequence as u64 * AudioFormat::SAMPLES_PER_FRAME as u64,
                    codec: AudioCodec::Pcm16,
                    flags: AudioPacketFlags::NONE,
                    byte_count: bytes.len(),
                    skipped_byte_count: skipped_count,
                    recovered: false,
                    skipped_codec: AudioCodec::Pcm16,
                    frame_slots: 1,
                    part: 0,
                    has_skipped: *has_skipped,
                    skipped_frame_slots: 1,
                    skipped_part: 0,
                    low_rate_copy: false,
                })
            }
            Scripted::Lost => PlayoutSlot::Lost { sequence: 0 },
            Scripted::Underrun => PlayoutSlot::Underrun,
            Scripted::Buffering => PlayoutSlot::Buffering,
        }
    }
}

type Reader = PcmFrameReader<Box<dyn FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot>>;

fn make_reader(slots: Vec<Scripted>) -> Reader {
    PcmFrameReader::new(Box::new(scripted_source(slots)), None)
}

/// Reads `slots` whole slots in render quanta of `quantum` interleaved
/// samples.
fn render(reader: &mut Reader, slots: usize, quantum: usize) -> Vec<f32> {
    let total = slots * SLOT_SAMPLES;
    let mut output = vec![f32::NAN; total];
    let mut offset = 0;
    while offset < total {
        let chunk = quantum.min(total - offset);
        reader.read(&mut output[offset..offset + chunk]);
        offset += chunk;
    }
    output
}

fn slot(output: &[f32], index: usize) -> &[f32] {
    &output[index * SLOT_SAMPLES..(index + 1) * SLOT_SAMPLES]
}

fn sines(range: std::ops::Range<usize>, frequency: f64) -> Vec<Scripted> {
    range.map(|i| frame(i, sine_slot(i, frequency))).collect()
}

/// Swift: "Contiguous frames play bit-exact after the initial fade-in, for any render quantum"
#[test]
fn contiguous_frames_are_exact() {
    for quantum in [2 * 64, 2 * 256, 2 * 341, 2 * 1024] {
        let frames: Vec<Vec<i16>> = (0..12).map(|i| sine_slot(i, 1000.0)).collect();
        let mut reader = make_reader(frames.iter().enumerate().map(|(i, f)| frame(i, f.clone())).collect());
        let output = render(&mut reader, 12, quantum);
        for (index, expected) in frames.iter().enumerate().skip(1) {
            assert_eq!(slot(&output, index), floats(expected).as_slice(), "quantum {quantum}, slot {index}");
        }
        // The first slot fades in from silence instead of starting at full level.
        assert!(output[0].abs() < 0.001);
        assert!(max_step(&output) <= sine_max_step(1000.0, 0.5) * 1.05);
    }
}

/// Swift: "Partial reads expose the unplayed remainder of the frame"
#[test]
fn partial_reads_expose_remainder() {
    let mut reader = make_reader(vec![frame(0, sine_slot(0, 1000.0))]);
    let mut buffer = vec![0f32; SLOT_SAMPLES / 4];
    reader.read(&mut buffer);
    assert!((reader.partially_played_frames() - 0.75).abs() < 1e-9);
    assert!((reader.shared().partially_played_frames() - 0.75).abs() < 1e-9);
}

/// Swift: "A single lost slot is concealed at full level, continuously"
#[test]
fn single_loss_is_concealed_at_full_level() {
    let mut script = sines(0..10, 1000.0);
    script.push(Scripted::Lost);
    script.extend(sines(11..20, 1000.0));
    let mut reader = make_reader(script);
    let output = render(&mut reader, 20, 2 * 256);
    let sine_rms = (0.5 / 2f64.sqrt()) as f32;
    assert!(rms(slot(&output, 10)) > 0.9 * sine_rms);
    assert!(max_step(&output[SLOT_SAMPLES..]) <= sine_max_step(1000.0, 0.5) * 1.2);
    let stats = reader.stats();
    assert_eq!(stats.concealed_frames, 1);
    assert_eq!(stats.concealments, 1);
    assert_eq!(stats.fade_ins, 1);
    assert_eq!(stats.fade_outs, 0);
}

/// Swift: "A long underrun fades out to exact silence and fades back in without a step"
#[test]
fn long_underrun_fades_out_and_in() {
    let mut script = sines(0..20, 440.0);
    script.extend(std::iter::repeat(Scripted::Underrun).take(40)); // 200 ms
    script.extend(sines(20..40, 440.0));
    let mut reader = make_reader(script);
    let output = render(&mut reader, 80, 2 * 256);
    // 50 ms of concealment (hold + decay) = 10 slots, then true silence.
    for index in 31..60 {
        assert!(slot(&output, index).iter().all(|&v| v == 0.0), "slot {index}");
    }
    // Concealment is audible right after the gap starts (no hard hole).
    assert!(rms(slot(&output, 20)) > 0.25);
    assert!(max_step(&output[SLOT_SAMPLES..]) <= sine_max_step(440.0, 0.5) * 1.3);
    let stats = reader.stats();
    assert_eq!(stats.fade_outs, 1);
    assert_eq!(stats.fade_ins, 1);
    assert_eq!(stats.concealed_frames, 40);
}

/// Swift: "Buffering before the first frame is silence and nothing is counted"
#[test]
fn initial_buffering_is_silence() {
    let mut reader = make_reader(vec![Scripted::Buffering, Scripted::Buffering, frame(0, sine_slot(0, 1000.0))]);
    let output = render(&mut reader, 3, 2 * 256);
    assert!(output[..2 * SLOT_SAMPLES].iter().all(|&v| v == 0.0));
    assert_eq!(reader.stats(), ConcealmentStats::default());
}

/// Swift: "A trimmed frame is crossfaded into its successor across the slot"
///
/// Like the Swift test, the scripted frame does not set `has_skipped`, so the
/// reader joins through its continuation crossfade (see
/// `trim_with_skipped_frame_crossfades_from_it` for the trim path itself).
#[test]
fn trim_is_crossfaded() {
    // 440 Hz: the skipped frame and its successor are out of phase, so a
    // hard splice would click.
    let mut script = sines(0..10, 440.0);
    script.push(Scripted::Frame {
        sequence: 11,
        samples: sine_slot(11, 440.0),
        skipped: Some(sine_slot(10, 440.0)),
        has_skipped: false,
    });
    script.extend(sines(12..20, 440.0));
    let mut reader = make_reader(script);
    let output = render(&mut reader, 19, 2 * 256);
    // Starts exactly like the skipped frame, ends exactly like frame 11.
    let crossfaded = slot(&output, 10);
    let skipped = floats(&sine_slot(10, 440.0));
    let next = floats(&sine_slot(11, 440.0));
    assert!((crossfaded[0] - skipped[0]).abs() < 1e-3);
    assert!((crossfaded[SLOT_SAMPLES - 1] - next[SLOT_SAMPLES - 1]).abs() < 1e-3);
    assert_eq!(slot(&output, 11), floats(&sine_slot(12, 440.0)).as_slice());
    assert!(max_step(&output[SLOT_SAMPLES..]) <= sine_max_step(440.0, 0.5) * 1.2);
    assert_eq!(reader.stats().crossfades, 1);
}

/// Rust-only companion of "A trimmed frame is crossfaded into its successor
/// across the slot" with `has_skipped` set, as the jitter buffer reports a
/// trim: the slot starts as the skipped frame itself (bit-exact) and ends as
/// its successor.
#[test]
fn trim_with_skipped_frame_crossfades_from_it() {
    let mut script = sines(0..10, 440.0);
    script.push(Scripted::Frame {
        sequence: 11,
        samples: sine_slot(11, 440.0),
        skipped: Some(sine_slot(10, 440.0)),
        has_skipped: true,
    });
    script.extend(sines(12..20, 440.0));
    let mut reader = make_reader(script);
    let output = render(&mut reader, 19, 2 * 341);
    let crossfaded = slot(&output, 10);
    let skipped = floats(&sine_slot(10, 440.0));
    let next = floats(&sine_slot(11, 440.0));
    // The weight of the first sample is rise(0) ≈ 1e-5.
    assert!((crossfaded[0] - skipped[0]).abs() < 1e-4);
    assert!((crossfaded[SLOT_SAMPLES - 1] - next[SLOT_SAMPLES - 1]).abs() < 1e-4);
    assert!(max_step(&output[SLOT_SAMPLES..]) <= sine_max_step(440.0, 0.5) * 1.2);
    let stats = reader.stats();
    assert_eq!(stats.crossfades, 1);
    assert_eq!(stats.concealments, 0);
}

/// Swift: "A jump without the skipped frame (overflow resync) is crossfaded too"
#[test]
fn jump_is_crossfaded() {
    let mut script = sines(0..10, 440.0);
    script.extend(sines(17..27, 440.0));
    let mut reader = make_reader(script);
    let output = render(&mut reader, 20, 2 * 256);
    assert!(max_step(&output[SLOT_SAMPLES..]) <= sine_max_step(440.0, 0.5) * 1.3);
    assert_eq!(reader.stats().crossfades, 1);
}

/// Swift: "Reset returns to silence: the next frame fades in"
#[test]
fn reset_fades_in_again() {
    let mut reader = make_reader(sines(0..4, 1000.0));
    render(&mut reader, 2, 2 * 256);
    reader.reset();
    let output = render(&mut reader, 2, 2 * 256);
    assert!(output[0].abs() < 0.001);
    assert_eq!(slot(&output, 1), floats(&sine_slot(3, 1000.0)).as_slice());
}
