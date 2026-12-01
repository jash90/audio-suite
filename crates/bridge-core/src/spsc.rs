//! Single-producer single-consumer ring buffer of `f32` samples (port of
//! Swift `SPSCRingBuffer.swift`).
//!
//! The Swift type is one class whose callers promise to write from one thread
//! and read from another; here the promise is a type: `spsc_ring` returns a
//! `SpscProducer` and a `SpscConsumer`, each `Send` but not `Clone`.
//! Capacity is rounded up to a power of two. `write`/`read` never allocate
//! and never lock.
//!
//! Memory ordering: the producer publishes samples with a release store of
//! `write_index`, the consumer loads it with acquire before reading; the
//! consumer publishes reclaimed slots with a release store of `read_index`,
//! the producer loads it with acquire before overwriting. Both indices are
//! monotonic `usize` counters (64-bit on every target we ship).

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Shared {
    storage: Box<[UnsafeCell<f32>]>,
    capacity: usize,
    mask: usize,
    write_index: AtomicUsize,
    read_index: AtomicUsize,
    write_calls: AtomicUsize,
    stored_samples: AtomicUsize,
    dropped_samples: AtomicUsize,
}

// SAFETY: slots are written only by the single producer before it publishes
// them (release store of `write_index`) and read only by the single consumer
// after it observes them (acquire load); the reverse holds for reclaiming.
// The API hands out exactly one producer and one consumer.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

impl Shared {
    fn available_to_read(&self) -> usize {
        self.write_index.load(Ordering::Acquire) - self.read_index.load(Ordering::Acquire)
    }

    fn available_to_write(&self) -> usize {
        self.capacity - self.available_to_read()
    }
}

/// Creates a ring that holds `capacity` samples (rounded up to a power of two).
pub fn spsc_ring(capacity: usize) -> (SpscProducer, SpscConsumer) {
    assert!(capacity > 0, "SPSC ring capacity must be positive");
    let capacity = capacity.next_power_of_two();
    let storage = (0..capacity).map(|_| UnsafeCell::new(0.0f32)).collect::<Vec<_>>().into_boxed_slice();
    let shared = Arc::new(Shared {
        storage,
        capacity,
        mask: capacity - 1,
        write_index: AtomicUsize::new(0),
        read_index: AtomicUsize::new(0),
        write_calls: AtomicUsize::new(0),
        stored_samples: AtomicUsize::new(0),
        dropped_samples: AtomicUsize::new(0),
    });
    (SpscProducer { shared: shared.clone() }, SpscConsumer { shared })
}

/// Diagnostics shared by both ends (relaxed counters: readouts, not sync).
macro_rules! common_accessors {
    () => {
        /// Samples the ring holds (power of two).
        pub fn capacity(&self) -> usize {
            self.shared.capacity
        }
        /// Cumulative producer `write` calls.
        pub fn write_call_count(&self) -> usize {
            self.shared.write_calls.load(Ordering::Relaxed)
        }
        /// Cumulative samples stored.
        pub fn stored_sample_count(&self) -> usize {
            self.shared.stored_samples.load(Ordering::Relaxed)
        }
        /// Cumulative samples dropped because the ring was full.
        pub fn dropped_sample_count(&self) -> usize {
            self.shared.dropped_samples.load(Ordering::Relaxed)
        }
        pub fn available_to_read(&self) -> usize {
            self.shared.available_to_read()
        }
        pub fn available_to_write(&self) -> usize {
            self.shared.available_to_write()
        }
    };
}

/// The writing end. Excess samples are dropped: the producer never blocks
/// and never overwrites unread samples.
pub struct SpscProducer {
    shared: Arc<Shared>,
}

impl SpscProducer {
    common_accessors!();

    /// Writes at most `src.len()` samples; returns how many were stored.
    pub fn write(&mut self, src: &[f32]) -> usize {
        let s = &*self.shared;
        let cursor = s.write_index.load(Ordering::Relaxed);
        let reader = s.read_index.load(Ordering::Acquire);
        let free = s.capacity - (cursor - reader);
        let to_write = src.len().min(free);
        s.write_calls.fetch_add(1, Ordering::Relaxed);
        s.stored_samples.fetch_add(to_write, Ordering::Relaxed);
        if to_write < src.len() {
            s.dropped_samples.fetch_add(src.len() - to_write, Ordering::Relaxed);
        }
        if to_write == 0 {
            return 0;
        }
        let start = cursor & s.mask;
        for (i, &sample) in src[..to_write].iter().enumerate() {
            // SAFETY: slot (start + i) & mask is free (see `Shared`).
            unsafe { *s.storage[(start + i) & s.mask].get() = sample };
        }
        s.write_index.store(cursor + to_write, Ordering::Release);
        to_write
    }
}

/// The reading end.
pub struct SpscConsumer {
    shared: Arc<Shared>,
}

impl SpscConsumer {
    common_accessors!();

    /// Reads at most `dst.len()` samples; returns how many were read.
    pub fn read(&mut self, dst: &mut [f32]) -> usize {
        let s = &*self.shared;
        let cursor = s.read_index.load(Ordering::Relaxed);
        let writer = s.write_index.load(Ordering::Acquire);
        let to_read = dst.len().min(writer - cursor);
        if to_read == 0 {
            return 0;
        }
        let start = cursor & s.mask;
        for (i, out) in dst[..to_read].iter_mut().enumerate() {
            // SAFETY: slot (start + i) & mask was published (see `Shared`).
            *out = unsafe { *s.storage[(start + i) & s.mask].get() };
        }
        s.read_index.store(cursor + to_read, Ordering::Release);
        to_read
    }

    /// Drops all buffered samples.
    pub fn reset(&mut self) {
        let writer = self.shared.write_index.load(Ordering::Acquire);
        self.shared.read_index.store(writer, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    //! Port of `SPSCRingBufferTests.swift`.
    use super::*;

    fn read_n(c: &mut SpscConsumer, n: usize) -> Vec<f32> {
        let mut out = vec![f32::NAN; n];
        let got = c.read(&mut out);
        out.truncate(got);
        out
    }

    #[test]
    fn capacity_rounds_up_to_power_of_two() {
        assert_eq!(spsc_ring(1).0.capacity(), 1);
        assert_eq!(spsc_ring(3).0.capacity(), 4);
        assert_eq!(spsc_ring(1_000).0.capacity(), 1_024);
        assert_eq!(spsc_ring(96_000).0.capacity(), 131_072);
    }

    #[test]
    fn write_then_read_preserves_order() {
        let (mut p, mut c) = spsc_ring(8);
        let input: Vec<f32> = (0..8).map(|i| i as f32).collect();
        assert_eq!(p.write(&input), 8);
        assert_eq!(read_n(&mut c, 8), input);
    }

    #[test]
    fn read_from_empty_returns_zero() {
        let (_p, mut c) = spsc_ring(8);
        assert!(read_n(&mut c, 4).is_empty());
        assert_eq!(c.available_to_read(), 0);
        assert_eq!(c.available_to_write(), 8);
    }

    #[test]
    fn read_returns_only_what_is_available() {
        let (mut p, mut c) = spsc_ring(8);
        p.write(&[1.0, 2.0, 3.0]);
        assert_eq!(read_n(&mut c, 8), vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn wrap_around_preserves_order() {
        let (mut p, mut c) = spsc_ring(4);
        p.write(&[1.0, 2.0, 3.0]);
        assert_eq!(read_n(&mut c, 3), vec![1.0, 2.0, 3.0]);
        assert_eq!(p.write(&[4.0, 5.0, 6.0, 7.0]), 4);
        assert_eq!(read_n(&mut c, 4), vec![4.0, 5.0, 6.0, 7.0]);
        assert_eq!(p.write(&[8.0, 9.0]), 2);
        assert_eq!(read_n(&mut c, 2), vec![8.0, 9.0]);
    }

    #[test]
    fn full_buffer_rejects_further_writes() {
        let (mut p, mut c) = spsc_ring(4);
        assert_eq!(p.write(&[1.0, 2.0, 3.0, 4.0]), 4);
        assert_eq!(p.available_to_write(), 0);
        assert_eq!(p.write(&[5.0]), 0);
        assert_eq!(read_n(&mut c, 4), vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn partial_write_returns_space_available() {
        let (mut p, mut c) = spsc_ring(4);
        assert_eq!(p.write(&[1.0, 2.0, 3.0]), 3);
        assert_eq!(p.write(&[4.0, 5.0, 6.0]), 1);
        assert_eq!(p.available_to_write(), 0);
        assert_eq!(read_n(&mut c, 4), vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn overflowed_writes_count_dropped_samples() {
        let (mut p, _c) = spsc_ring(4);
        assert_eq!(p.write(&[1.0, 2.0, 3.0]), 3);
        assert_eq!(p.write(&[4.0, 5.0, 6.0]), 1);
        assert_eq!(p.write_call_count(), 2);
        assert_eq!(p.stored_sample_count(), 4);
        assert_eq!(p.dropped_sample_count(), 2);
        assert_eq!(p.stored_sample_count() + p.dropped_sample_count(), 6);
    }

    #[test]
    fn full_write_counts_whole_chunk_dropped() {
        let (mut p, _c) = spsc_ring(8);
        let input: Vec<f32> = (0..8).map(|i| i as f32).collect();
        assert_eq!(p.write(&input), 8);
        assert_eq!(p.write(&[9.0, 10.0, 11.0, 12.0]), 0);
        assert_eq!(p.write_call_count(), 2);
        assert_eq!(p.stored_sample_count(), 8);
        assert_eq!(p.dropped_sample_count(), 4);
    }

    #[test]
    fn steady_streaming_drops_nothing() {
        let (mut p, mut c) = spsc_ring(8);
        for batch in 0..10 {
            let input: Vec<f32> = (0..4).map(|i| (batch * 4 + i) as f32).collect();
            assert_eq!(p.write(&input), 4);
            assert_eq!(read_n(&mut c, 4), input);
        }
        assert_eq!(c.write_call_count(), 10);
        assert_eq!(c.stored_sample_count(), 40);
        assert_eq!(c.dropped_sample_count(), 0);
    }

    #[test]
    fn reset_drops_buffered_samples() {
        let (mut p, mut c) = spsc_ring(8);
        p.write(&[1.0, 2.0, 3.0]);
        c.reset();
        assert_eq!(c.available_to_read(), 0);
        assert_eq!(c.available_to_write(), 8);
        assert!(read_n(&mut c, 3).is_empty());
        assert_eq!(p.write(&[7.0, 8.0]), 2);
        assert_eq!(read_n(&mut c, 2), vec![7.0, 8.0]);
    }

    #[test]
    fn concurrent_producer_consumer_preserves_order() {
        let (mut p, mut c) = spsc_ring(1_024);
        let total = 2_000_000usize;
        let max_chunk = 2_000usize;
        // Deterministic pseudo-random chunk sizes (xorshift).
        fn next(state: &mut u64) -> usize {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state as usize
        }
        let producer = std::thread::spawn(move || {
            let mut rng = 0x9E37_79B9_7F4A_7C15u64;
            let mut next_sample = 0usize;
            let mut block = vec![0f32; max_chunk];
            while next_sample < total {
                let chunk = (next(&mut rng) % max_chunk + 1).min(total - next_sample);
                for (i, v) in block[..chunk].iter_mut().enumerate() {
                    *v = (next_sample + i) as f32;
                }
                let mut written = 0;
                while written < chunk {
                    written += p.write(&block[written..chunk]);
                }
                next_sample += chunk;
            }
        });
        let mut rng = 0xD1B5_4A32_D192_ED03u64;
        let mut expected = 0usize;
        let mut buffer = vec![f32::NAN; max_chunk];
        let mut mismatch = None;
        while expected < total {
            let count = (next(&mut rng) % max_chunk + 1).min(total - expected);
            let got = c.read(&mut buffer[..count]);
            for (i, &v) in buffer[..got].iter().enumerate() {
                if v != (expected + i) as f32 && mismatch.is_none() {
                    mismatch = Some(expected + i);
                }
            }
            expected += got;
        }
        producer.join().unwrap();
        assert_eq!(mismatch, None);
        assert_eq!(c.available_to_read(), 0);
    }
}
