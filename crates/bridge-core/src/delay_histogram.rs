//! Sliding-window histogram of per-packet relative network delay (port of
//! Swift `DelayHistogram.swift`). Pure value type: no clocks, no locks;
//! nothing allocates after construction.

/// Percentile snapshot of the relative delay over the window, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DelayPercentiles {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub sample_count: usize,
}

/// Each sample contributes `arrival - media - min(arrival - media)` over the
/// samples still inside the window: the fastest observed path anchors the
/// distribution at zero. Sample times must be non-decreasing.
#[derive(Clone, Debug)]
pub struct DelayHistogram {
    window: f64,
    capacity: usize,
    times: Vec<f64>,
    offsets: Vec<f64>,
    head: usize,
    count: usize,
    /// The stored offsets in ascending order.
    sorted: Vec<f64>,
}

impl Default for DelayHistogram {
    fn default() -> Self {
        Self::new(10.0, 2048)
    }
}

impl DelayHistogram {
    pub fn new(window: f64, capacity: usize) -> Self {
        assert!(window > 0.0, "DelayHistogram window must be positive");
        assert!(capacity > 0, "DelayHistogram capacity must be positive");
        Self {
            window,
            capacity,
            times: vec![0.0; capacity],
            offsets: vec![0.0; capacity],
            head: 0,
            count: 0,
            sorted: Vec::with_capacity(capacity),
        }
    }

    /// Ring capacity that holds `window` seconds at `packets_per_second`
    /// with 25 % headroom.
    pub fn capacity_for(window: f64, packets_per_second: f64) -> usize {
        (window * packets_per_second * 1.25).ceil() as usize + 64
    }

    /// Records one packet.
    pub fn record(&mut self, arrival_time: f64, media_time: f64) {
        let offset = arrival_time - media_time;
        if self.count == self.capacity {
            let oldest = self.offsets[self.head];
            self.remove_sorted(oldest);
            self.times[self.head] = arrival_time;
            self.offsets[self.head] = offset;
            self.head = (self.head + 1) % self.capacity;
        } else {
            let tail = (self.head + self.count) % self.capacity;
            self.times[tail] = arrival_time;
            self.offsets[tail] = offset;
            self.count += 1;
        }
        let index = self.insertion_index(offset);
        self.sorted.insert(index, offset);
    }

    /// Smallest stored `arrival - media` offset (does not prune).
    pub fn minimum_offset(&self) -> Option<f64> {
        self.sorted.first().copied()
    }

    /// Prunes expired samples and returns the nearest-rank percentiles.
    pub fn percentiles(&mut self, now: f64) -> Option<DelayPercentiles> {
        self.prune(now);
        if self.count == 0 {
            return None;
        }
        Some(DelayPercentiles {
            p50: self.rank(0.50),
            p95: self.rank(0.95),
            p99: self.rank(0.99),
            max: self.sorted[self.count - 1] - self.sorted[0],
            sample_count: self.count,
        })
    }

    /// Nearest-rank `fraction` quantile (1 = max) after pruning.
    pub fn quantile(&mut self, fraction: f64, now: f64) -> Option<f64> {
        self.prune(now);
        if self.count == 0 {
            return None;
        }
        Some(self.rank(fraction))
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
        self.sorted.clear();
    }

    fn rank(&self, fraction: f64) -> f64 {
        let index = ((fraction * self.count as f64).ceil() as i64).clamp(1, self.count as i64) as usize;
        self.sorted[index - 1] - self.sorted[0]
    }

    fn prune(&mut self, now: f64) {
        let cutoff = now - self.window;
        while self.count > 0 && self.times[self.head] < cutoff {
            let oldest = self.offsets[self.head];
            self.remove_sorted(oldest);
            self.head = (self.head + 1) % self.capacity;
            self.count -= 1;
        }
    }

    fn insertion_index(&self, value: f64) -> usize {
        self.sorted.partition_point(|&v| v < value)
    }

    fn remove_sorted(&mut self, value: f64) {
        let index = self.insertion_index(value);
        if index < self.sorted.len() && self.sorted[index] == value {
            self.sorted.remove(index);
        }
    }
}

#[cfg(test)]
mod tests {
    //! Port of `DelayHistogramTests.swift` (behaviour, same scenarios).
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn nearest_rank_percentiles() {
        let mut h = DelayHistogram::new(10.0, 256);
        // 100 samples with relative delays 0, 1, ..., 99 ms.
        for i in 0..100 {
            let t = i as f64 * 0.01;
            h.record(t + i as f64 * 0.001, t);
        }
        let p = h.percentiles(1.0).unwrap();
        assert_eq!(p.sample_count, 100);
        assert!(close(p.p50, 0.049));
        assert!(close(p.p95, 0.094));
        assert!(close(p.p99, 0.098));
        assert!(close(p.max, 0.099));
    }

    #[test]
    fn single_sample_is_every_percentile() {
        let mut h = DelayHistogram::default();
        h.record(5.0, 1.0);
        let p = h.percentiles(5.0).unwrap();
        assert_eq!((p.p50, p.p95, p.p99, p.max, p.sample_count), (0.0, 0.0, 0.0, 0.0, 1));
    }

    #[test]
    fn samples_expire_and_minimum_reanchors() {
        let mut h = DelayHistogram::new(1.0, 64);
        h.record(0.0, 0.0); // fastest, offset 0
        h.record(0.5, 0.45); // offset 50 ms
        h.record(1.2, 1.17); // offset 30 ms
        // At t = 1.2 the first sample (t = 0) left the window.
        let p = h.percentiles(1.2).unwrap();
        assert_eq!(p.sample_count, 2);
        assert!(close(p.max, 0.02));
        assert!(h.percentiles(10.0).is_none());
    }

    #[test]
    fn recording_past_capacity_overwrites_oldest() {
        let mut h = DelayHistogram::new(100.0, 4);
        for i in 0..6 {
            h.record(i as f64, i as f64 - i as f64 * 0.01);
        }
        let p = h.percentiles(6.0).unwrap();
        assert_eq!(p.sample_count, 4);
        assert!(close(p.max, 0.03)); // offsets 0.02...0.05 remain
    }

    #[test]
    fn reset_forgets_every_sample() {
        let mut h = DelayHistogram::default();
        h.record(1.0, 0.5);
        h.reset();
        assert!(h.percentiles(1.0).is_none());
        assert!(h.minimum_offset().is_none());
    }

    #[test]
    fn anchors_at_fastest_path_even_when_recorded_late() {
        let mut h = DelayHistogram::default();
        h.record(1.0, 0.9); // 100 ms
        h.record(1.1, 1.09); // 10 ms: the fast path
        let p = h.percentiles(1.1).unwrap();
        assert!(close(p.max, 0.09));
        assert!(close(h.minimum_offset().unwrap(), 0.01));
    }
}
