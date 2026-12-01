//! Port of `JitterBufferTests.swift`: the same scenarios and expectations.

use bridge_core::*;

const FRAME: f64 = AudioFormat::FRAME_DURATION;

/// The frame-count tuning the Swift unit tests were written against.
fn frame_count_config() -> JitterBufferConfig {
    JitterBufferConfig {
        min_target_frames: 4,
        max_target_frames: 8,
        overflow_frames: 16,
        latency_trim_slack_frames: Some(2),
        ..JitterBufferConfig::default()
    }
}

fn packet(sequence: u32, stream_frame: u64, flags: AudioPacketFlags) -> AudioPacket {
    AudioPacket::new(
        AudioCodec::Pcm16,
        sequence,
        stream_frame * AudioFormat::SAMPLES_PER_FRAME as u64,
        vec![0x5A],
    )
    .with_flags(flags)
}

fn p(sequence: u32, stream_frame: u64) -> AudioPacket {
    packet(sequence, stream_frame, AudioPacketFlags::NONE)
}

fn insert_at(b: &JitterBuffer, sequence: u32, stream_frame: u64, flags: AudioPacketFlags) {
    b.insert(&packet(sequence, stream_frame, flags), stream_frame as f64 * FRAME);
}

fn insert(b: &JitterBuffer, sequences: &[u32]) {
    for &s in sequences {
        insert_at(b, s, s as u64, AudioPacketFlags::NONE);
    }
}

fn packets(sequences: &[u32]) -> Vec<JitterBufferOutput> {
    sequences.iter().map(|&s| JitterBufferOutput::Packet(p(s, s as u64))).collect()
}

fn pops(b: &JitterBuffer, n: usize) -> Vec<JitterBufferOutput> {
    (0..n).map(|_| b.pop()).collect()
}

fn redundant_copy(sequence: u32) -> AudioPacket {
    let mut copy = p(sequence, sequence as u64);
    copy.is_redundant = true;
    copy
}

use JitterBufferOutput::{Buffering, Lost, Underrun};

#[test]
fn latency_presets_are_valid() {
    let presets = [
        (JitterLatencyMode::Low, 20, 120, 0.99, 10.0),
        (JitterLatencyMode::Balanced, 30, 300, 1.0, 45.0),
        (JitterLatencyMode::Safe, 80, 500, 1.0, 90.0),
    ];
    for (mode, min_ms, max_ms, quantile, window) in presets {
        let c = JitterBufferConfig::latency(mode);
        assert_eq!(c.min_target_frames * AudioFormat::FRAME_DURATION_MS, min_ms);
        assert_eq!(c.max_target_frames * AudioFormat::FRAME_DURATION_MS, max_ms);
        assert_eq!(c.delay_quantile, quantile);
        assert_eq!(c.delay_window_seconds, window);
        assert!(c.min_target_frames <= c.max_target_frames);
        assert!(c.max_target_frames < c.overflow_frames);
        assert!(c.overflow_frames < JitterBuffer::SLOT_COUNT - 16);
        assert_eq!(c.target_estimator, TargetEstimator::DelayPercentile);
        assert_eq!(c.frame_duration, AudioFormat::FRAME_DURATION);
    }
    let d = JitterBufferConfig::default();
    assert_eq!(d.min_target_frames * AudioFormat::FRAME_DURATION_MS, 40);
    assert_eq!(d.max_target_frames * AudioFormat::FRAME_DURATION_MS, 80);
    assert_eq!(d.overflow_frames * AudioFormat::FRAME_DURATION_MS, 160);
    assert_eq!(d.latency_trim_slack_frames.unwrap() * AudioFormat::FRAME_DURATION_MS, 20);
    assert_eq!(AudioFormat::FRAME_DURATION_MS as f64 / d.latency_trim_window_seconds, 10.0);
}

#[test]
fn stays_buffering_until_depth_reaches_target() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2]);
    assert_eq!(b.pop(), Buffering);
    assert_eq!(b.pop(), Buffering);
    assert_eq!(b.stats().depth_frames, 3);
    assert_eq!(b.stats().buffering_pops, 0);
    insert(&b, &[3]);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(0, 0)));
}

#[test]
fn plays_in_order() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3, 4, 5]);
    assert_eq!(pops(&b, 6), packets(&[0, 1, 2, 3, 4, 5]));
    let s = b.stats();
    assert_eq!((s.lost, s.late, s.depth_frames, s.received), (0, 0, 0, 6));
}

#[test]
fn reorder_within_window_plays_in_order() {
    let b = JitterBuffer::new(frame_count_config());
    b.insert(&p(0, 0), 0.0 * FRAME);
    b.insert(&p(2, 2), 1.0 * FRAME);
    b.insert(&p(1, 1), 2.0 * FRAME);
    b.insert(&p(3, 3), 3.0 * FRAME);
    assert_eq!(pops(&b, 4), packets(&[0, 1, 2, 3]));
    assert_eq!(b.stats().late, 0);
}

#[test]
fn duplicates_are_discarded() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3]);
    insert_at(&b, 1, 4, AudioPacketFlags::NONE);
    assert_eq!(pops(&b, 4), packets(&[0, 1, 2, 3]));
    assert_eq!(b.stats().duplicates, 1);
    assert_eq!(b.stats().depth_frames, 0);
}

#[test]
fn late_packets_are_discarded() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3, 4]);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(0, 0)));
    b.insert(&p(0, 0), 5.0 * FRAME);
    assert_eq!(b.stats().late, 1);
    assert_eq!(b.stats().depth_frames, 4);
    assert_eq!(pops(&b, 4), packets(&[1, 2, 3, 4]));
}

#[test]
fn missing_frame_is_reported_lost() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 3, 4, 5, 6]);
    assert_eq!(
        pops(&b, 4),
        vec![
            JitterBufferOutput::Packet(p(0, 0)),
            JitterBufferOutput::Packet(p(1, 1)),
            Lost { sequence: 2 },
            JitterBufferOutput::Packet(p(3, 3)),
        ]
    );
    assert_eq!(b.stats().lost, 1);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(4, 4)));
    assert_eq!(b.stats().lost, 1);
}

#[test]
fn wrap_around_playback() {
    let b = JitterBuffer::new(frame_count_config());
    let m = u32::MAX;
    b.insert(&p(m - 2, 0), 0.0);
    b.insert(&p(m - 1, 1), FRAME);
    b.insert(&p(m, 2), 2.0 * FRAME);
    b.insert(&p(0, 3), 3.0 * FRAME);
    assert_eq!(
        pops(&b, 4),
        vec![
            JitterBufferOutput::Packet(p(m - 2, 0)),
            JitterBufferOutput::Packet(p(m - 1, 1)),
            JitterBufferOutput::Packet(p(m, 2)),
            JitterBufferOutput::Packet(p(0, 3)),
        ]
    );
    insert_at(&b, 1, 4, AudioPacketFlags::NONE);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(1, 4)));
}

#[test]
fn wrap_around_loss() {
    let b = JitterBuffer::new(frame_count_config());
    let m = u32::MAX;
    b.insert(&p(m - 2, 0), 0.0);
    b.insert(&p(m - 1, 1), FRAME);
    b.insert(&p(0, 2), 2.0 * FRAME);
    b.insert(&p(1, 3), 3.0 * FRAME);
    b.insert(&p(2, 4), 4.0 * FRAME);
    b.insert(&p(3, 5), 5.0 * FRAME);
    assert_eq!(
        pops(&b, 4),
        vec![
            JitterBufferOutput::Packet(p(m - 2, 0)),
            JitterBufferOutput::Packet(p(m - 1, 1)),
            Lost { sequence: m },
            JitterBufferOutput::Packet(p(0, 2)),
        ]
    );
    assert_eq!(b.stats().lost, 1);
    assert_eq!(b.stats().late, 0);
}

#[test]
fn discontinuity_resets_and_rebuffers() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3, 4]);
    assert_eq!(pops(&b, 2), packets(&[0, 1]));
    insert_at(&b, 100, 100, AudioPacketFlags::DISCONTINUITY);
    assert_eq!(b.stats().depth_frames, 1);
    assert_eq!(b.pop(), Buffering);
    insert(&b, &[101, 102, 103]);
    assert_eq!(
        pops(&b, 4),
        vec![
            JitterBufferOutput::Packet(packet(100, 100, AudioPacketFlags::DISCONTINUITY)),
            JitterBufferOutput::Packet(p(101, 101)),
            JitterBufferOutput::Packet(p(102, 102)),
            JitterBufferOutput::Packet(p(103, 103)),
        ]
    );
    let s = b.stats();
    assert_eq!((s.lost, s.late, s.duplicates, s.received), (0, 0, 0, 9));
    assert_eq!(s.rebuffers, 0);
    assert_eq!(s.buffering_pops, 1);
}

#[test]
fn overflow_resyncs_to_target() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &(0..16).collect::<Vec<_>>());
    assert_eq!(b.stats().overflow_dropped, 0);
    insert(&b, &[16]);
    let s = b.stats();
    assert_eq!(s.overflow_dropped, 13);
    assert_eq!(s.depth_frames, 4);
    assert_eq!(pops(&b, 4), packets(&[13, 14, 15, 16]));
}

#[test]
fn underrun_waits_for_late_frame() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3]);
    pops(&b, 4);
    assert_eq!(b.pop(), Underrun);
    assert_eq!(b.pop(), Underrun);
    insert(&b, &[4, 5]);
    assert_eq!(b.pop(), Underrun);
    insert(&b, &[6, 7]);
    assert_eq!(pops(&b, 2), packets(&[4, 5]));
    let s = b.stats();
    assert_eq!((s.underruns, s.underrun_frames, s.wait_frames, s.lost, s.late), (1, 2, 1, 0, 0));
}

#[test]
fn missing_frame_waits_below_target() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3]);
    pops(&b, 2);
    insert(&b, &[4]);
    pops(&b, 2);
    insert(&b, &[6]);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(4, 4)));
    assert_eq!(b.pop(), Underrun);
    insert(&b, &[5, 7, 8, 9]);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(5, 5)));
    insert(&b, &[11, 12, 13, 14]);
    assert_eq!(pops(&b, 4), packets(&[6, 7, 8, 9]));
    assert_eq!(b.pop(), Lost { sequence: 10 });
    assert_eq!(b.stats().lost, 1);
}

#[test]
fn sustained_stall_returns_to_buffering() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3]);
    pops(&b, 4);
    for _ in 0..8 {
        assert_eq!(b.pop(), Underrun);
    }
    let s = b.stats();
    assert_eq!((s.underruns, s.underrun_frames, s.rebuffers, s.buffering_pops), (1, 8, 1, 0));
    assert_eq!(b.pop(), Buffering);
    assert_eq!(b.stats().buffering_pops, 1);
    insert(&b, &[20, 21, 22, 23]);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(20, 20)));
}

#[test]
fn redundant_copy_recovers_loss() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 3, 4, 5]);
    b.insert(&redundant_copy(2), 5.0 * FRAME);
    b.insert(&redundant_copy(1), 4.0 * FRAME);
    assert_eq!(pops(&b, 6), packets(&[0, 1, 2, 3, 4, 5]));
    let s = b.stats();
    assert_eq!((s.recovered, s.lost, s.duplicates, s.received, s.redundant_received), (1, 0, 0, 5, 2));
}

#[test]
fn late_primary_supersedes_copy() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1]);
    b.insert(&redundant_copy(2), 2.0 * FRAME);
    insert(&b, &[2, 3]);
    insert_at(&b, 3, 3, AudioPacketFlags::NONE);
    pops(&b, 4);
    let s = b.stats();
    assert_eq!((s.recovered, s.duplicates, s.played), (0, 1, 4));
}

#[test]
fn late_copy_is_counted_separately() {
    let b = JitterBuffer::new(frame_count_config());
    insert(&b, &[0, 1, 2, 3]);
    b.pop();
    b.insert(&redundant_copy(0), 3.0 * FRAME);
    assert_eq!(b.stats().redundant_late, 1);
    assert_eq!(b.stats().late, 0);
}

#[test]
fn stale_frames_after_discontinuity_are_rejected() {
    let b = JitterBuffer::new(frame_count_config());
    insert_at(&b, 100, 100, AudioPacketFlags::DISCONTINUITY);
    b.insert(&redundant_copy(98), 100.0 * FRAME);
    insert(&b, &[99]);
    let s = b.stats();
    assert_eq!((s.depth_frames, s.late, s.redundant_late), (1, 1, 1));
}

#[test]
fn delay_percentile_target_rises_and_falls_slowly() {
    let config = JitterBufferConfig {
        min_target_frames: 6,
        max_target_frames: 24,
        delay_window_seconds: 1.0,
        ..JitterBufferConfig::default()
    };
    let b = JitterBuffer::new(config);
    let per_second = (1.0 / FRAME).round() as u32;
    for frame in 0..2 * per_second {
        insert_at(&b, frame, frame as u64, AudioPacketFlags::NONE);
        if frame >= 20 {
            b.pop();
        }
    }
    assert_eq!(b.stats().target_frames, 6);
    for frame in 400..416u32 {
        b.insert(&p(frame, frame as u64), 2.0 + 0.080);
    }
    assert!(b.stats().target_frames >= 16);
    for frame in 520..520 + 4 * per_second {
        insert_at(&b, frame, frame as u64, AudioPacketFlags::NONE);
        b.pop();
    }
    assert!(b.stats().target_frames >= 16);
    for frame in 1320..1320 + 8 * per_second {
        insert_at(&b, frame, frame as u64, AudioPacketFlags::NONE);
        b.pop();
    }
    let settled = b.stats().target_frames;
    assert!(settled > 6 && settled <= 14, "settled {settled}");
}

#[test]
fn balanced_covers_the_maximum() {
    let b = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
    for frame in 0..2000u32 {
        let send = frame as f64 * FRAME;
        let arrival = if (5.0..5.15).contains(&send) { 5.15 } else { send };
        b.insert(&p(frame, frame as u64), arrival);
    }
    assert_eq!(b.stats().target_frames, 32);
}

#[test]
fn outage_does_not_pin_target() {
    let b = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
    for frame in 0..1000u32 {
        let send = frame as f64 * FRAME;
        let arrival = if (1.0..4.0).contains(&send) { 4.0 } else { send };
        b.insert(&p(frame, frame as u64), arrival);
    }
    assert!(
        b.stats().target_frames
            < JitterBufferConfig::latency(JitterLatencyMode::Balanced).max_target_frames
    );
}

#[test]
fn cushion_anchors_at_fastest_path() {
    let config =
        JitterBufferConfig { min_target_frames: 3, max_target_frames: 12, ..JitterBufferConfig::default() };
    let b = JitterBuffer::new(config);
    b.insert(&p(4, 4), 0.0205);
    b.insert(&p(5, 5), 0.0255);
    b.insert(&p(0, 0), 0.055);
    b.insert(&p(1, 1), 0.0555);
    b.insert(&p(2, 2), 0.056);
    b.insert(&p(3, 3), 0.0565);
    b.insert(&p(6, 6), 0.0575);
    assert_eq!(b.stats().target_frames, 12);
    assert_eq!(b.pop(), JitterBufferOutput::Packet(p(0, 0)));
}

#[test]
fn surplus_depth_is_trimmed() {
    let config =
        JitterBufferConfig { min_target_frames: 3, max_target_frames: 12, ..JitterBufferConfig::default() };
    let b = JitterBuffer::new(config);
    let mut last_played: Option<u32> = None;
    let mut in_order = true;
    let mut trimmed_after = 0;
    for frame in 0..2000u32 {
        insert_at(&b, frame, frame as u64, AudioPacketFlags::NONE);
        if frame < 15 {
            continue;
        }
        if let JitterBufferOutput::Packet(pk) = b.pop() {
            if let Some(l) = last_played {
                if !sequence_is_after(pk.sequence, l) {
                    in_order = false;
                }
            }
            last_played = Some(pk.sequence);
        }
        if frame == 15 + 500 {
            trimmed_after = b.stats().trimmed;
        }
    }
    let s = b.stats();
    assert!(in_order);
    assert_eq!(s.target_frames, 3);
    assert!(trimmed_after <= 5);
    assert!(s.depth_frames <= 3 + 4);
    assert!(s.trimmed >= 8);
    assert_eq!((s.lost, s.late), (0, 0));
}

#[test]
fn depth_within_slack_is_not_trimmed() {
    let config =
        JitterBufferConfig { min_target_frames: 3, max_target_frames: 12, ..JitterBufferConfig::default() };
    let b = JitterBuffer::new(config);
    for frame in 0..1000u32 {
        insert_at(&b, frame, frame as u64, AudioPacketFlags::NONE);
        if frame >= 4 {
            b.pop();
        }
    }
    assert_eq!(b.stats().trimmed, 0);
}

#[test]
fn apply_config_resets_and_applies() {
    let b = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
    insert(&b, &[0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(b.stats().depth_frames, 7);
    assert_eq!(b.stats().target_frames, 6);
    b.apply_config(JitterBufferConfig::latency(JitterLatencyMode::Low));
    let s = b.stats();
    assert_eq!((s.depth_frames, s.target_frames), (0, 4));
    assert_eq!(b.pop(), Buffering);
}
