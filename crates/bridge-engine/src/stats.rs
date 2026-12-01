//! Receiver telemetry as JSON lines (Swift `StatsJSONLWriter` / `StatsLine`).
//!
//! One line per interval (1 s on iOS) with the jitter-buffer counters and
//! the UDP receiver's counters. Key names follow the Swift `StatsLine` and
//! are written in sorted order like Swift's `.sortedKeys`. Fields that
//! belong to the playout side (output latency, concealment, codec) are not
//! known here; the pipeline adds them through [`StatsLine::extra`].

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_core::{AudioFormat, JitterBufferStats, JitterLatencyMode, StreamProfile};
use serde::Serialize;
use serde_json::Value;

use crate::jsonl::RollingJsonlWriter;
use crate::udp_receiver::UdpReceiverCounters;

/// One sample of receiver telemetry.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsLine {
    /// Wall-clock unix timestamp of the sample.
    pub timestamp: f64,
    pub received: usize,
    pub played: usize,
    pub lost: usize,
    pub late: usize,
    pub duplicates: usize,
    pub overflow_dropped: usize,
    pub underruns: usize,
    pub rebuffers: usize,
    pub buffering_pops: usize,
    pub depth_frames: usize,
    pub target_frames: usize,
    /// RFC 3550 interarrival jitter estimate.
    pub jitter_ms: f64,
    /// Relative-delay distribution, in ms.
    pub delay_p50_ms: f64,
    pub delay_p95_ms: f64,
    pub delay_p99_ms: f64,
    pub delay_max_ms: f64,
    /// Largest gap between consecutive packets in this interval, in ms.
    pub max_inter_arrival_gap_ms: f64,
    /// low / balanced / safe.
    pub latency_mode: String,
    /// Datagrams dropped as malformed since start.
    pub malformed: u64,
    /// Frames skipped by the latency trim since start.
    pub trimmed: usize,
    pub redundant_received: usize,
    pub recovered: usize,
    pub underrun_frames: usize,
    pub wait_frames: usize,
    /// Playout frame length in ms (depth / target are in frames).
    pub frame_ms: usize,
    /// Name of the active Mac ("" = none).
    pub source: String,
    /// Datagrams from non-active Macs dropped since start.
    pub foreign_dropped: u64,
    /// "lan" / "wan".
    pub profile: String,
    /// Audio UDP payload bytes received since start.
    pub bytes_total: u64,
    /// Not in the Swift line: accepted datagrams, ignored mic datagrams and
    /// keepalives, and keepalives sent since start.
    pub datagrams: u64,
    pub ignored: u64,
    pub keepalives_sent: u64,
    /// Further fields (playout side), merged into the same object.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl StatsLine {
    /// Builds a line from the jitter-buffer stats and the receiver counters.
    pub fn new(
        timestamp: f64,
        jitter: &JitterBufferStats,
        receiver: &UdpReceiverCounters,
        max_inter_arrival_gap_seconds: f64,
        profile: StreamProfile,
        latency_mode: JitterLatencyMode,
        source: &str,
    ) -> Self {
        Self {
            timestamp,
            received: jitter.received,
            played: jitter.played,
            lost: jitter.lost,
            late: jitter.late,
            duplicates: jitter.duplicates,
            overflow_dropped: jitter.overflow_dropped,
            underruns: jitter.underruns,
            rebuffers: jitter.rebuffers,
            buffering_pops: jitter.buffering_pops,
            depth_frames: jitter.depth_frames,
            target_frames: jitter.target_frames,
            jitter_ms: jitter.jitter_seconds * 1000.0,
            delay_p50_ms: jitter.delay_p50_seconds * 1000.0,
            delay_p95_ms: jitter.delay_p95_seconds * 1000.0,
            delay_p99_ms: jitter.delay_p99_seconds * 1000.0,
            delay_max_ms: jitter.delay_max_seconds * 1000.0,
            max_inter_arrival_gap_ms: max_inter_arrival_gap_seconds * 1000.0,
            latency_mode: match latency_mode {
                JitterLatencyMode::Low => "low",
                JitterLatencyMode::Balanced => "balanced",
                JitterLatencyMode::Safe => "safe",
            }
            .to_owned(),
            malformed: receiver.malformed,
            trimmed: jitter.trimmed,
            redundant_received: jitter.redundant_received,
            recovered: jitter.recovered,
            underrun_frames: jitter.underrun_frames,
            wait_frames: jitter.wait_frames,
            frame_ms: AudioFormat::FRAME_DURATION_MS,
            source: source.to_owned(),
            foreign_dropped: receiver.foreign,
            profile: match profile {
                StreamProfile::Lan => "lan",
                StreamProfile::Wan => "wan",
            }
            .to_owned(),
            bytes_total: receiver.bytes,
            datagrams: receiver.datagrams,
            ignored: receiver.ignored,
            keepalives_sent: receiver.keepalives_sent,
            extra: BTreeMap::new(),
        }
    }

    /// Compact JSON with keys sorted at every level.
    pub fn encode(&self) -> Vec<u8> {
        let sorted = sort_keys(serde_json::to_value(self).unwrap_or(Value::Null));
        serde_json::to_vec(&sorted).unwrap_or_default()
    }
}

fn sort_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map.into_iter().map(|(k, v)| (k, sort_keys(v))).collect();
            serde_json::to_value(sorted).unwrap_or(Value::Null)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sort_keys).collect()),
        other => other,
    }
}

/// Seconds since the unix epoch, for [`StatsLine::timestamp`].
pub fn unix_timestamp() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Writes one [`StatsLine`] per interval from a sampling closure, on its own
/// thread. File access stays on the [`RollingJsonlWriter`] thread.
pub struct StatsSampler {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl StatsSampler {
    /// iOS samples once a second.
    pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(1);

    pub fn start<F>(path: impl Into<PathBuf>, max_bytes: u64, interval: Duration, mut sample: F) -> io::Result<Self>
    where
        F: FnMut() -> StatsLine + Send + 'static,
    {
        let writer = RollingJsonlWriter::new(path, max_bytes)?;
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name("stats-sampler".into()).spawn(move || {
            let mut next = Instant::now() + interval;
            loop {
                {
                    let (lock, condvar) = &*flag;
                    let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if *stopped {
                            return;
                        }
                        let now = Instant::now();
                        if now >= next {
                            break;
                        }
                        stopped = condvar.wait_timeout(stopped, next - now).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
                next += interval;
                writer.append(sample().encode());
            }
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    /// Stops sampling; lines already taken are still written.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        {
            let (lock, condvar) = &*self.stop;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            condvar.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for StatsSampler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsonl::tests::{wait_until, TempPath};

    #[test]
    fn line_keys_are_sorted_and_named_like_swift() {
        let jitter = JitterBufferStats { received: 7, jitter_seconds: 0.002, ..Default::default() };
        let receiver = UdpReceiverCounters { malformed: 1, bytes: 640, ..Default::default() };
        let mut line = StatsLine::new(
            1.5,
            &jitter,
            &receiver,
            0.012,
            StreamProfile::Wan,
            JitterLatencyMode::Balanced,
            "Studio Mac",
        );
        line.extra.insert("codec".into(), Value::from("opus"));
        let text = String::from_utf8(line.encode()).unwrap();
        let keys: Vec<String> = match serde_json::from_str::<Value>(&text).unwrap() {
            Value::Object(map) => map.keys().cloned().collect(),
            _ => panic!("not an object"),
        };
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        // serde_json keeps object keys sorted unless `preserve_order` is on;
        // check the raw text order too.
        let positions: Vec<usize> = sorted.iter().map(|k| text.find(&format!("\"{k}\":")).unwrap()).collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{text}");
        for needle in [
            "\"received\":7",
            "\"jitterMs\":2.0",
            "\"maxInterArrivalGapMs\":12.0",
            "\"profile\":\"wan\"",
            "\"latencyMode\":\"balanced\"",
            "\"malformed\":1",
            "\"bytesTotal\":640",
            "\"frameMs\":5",
            "\"source\":\"Studio Mac\"",
            "\"codec\":\"opus\"",
        ] {
            assert!(text.contains(needle), "{needle} missing in {text}");
        }
    }

    #[test]
    fn sampler_writes_one_line_per_interval() {
        let temp = TempPath::new("StatsSamplerTests");
        let mut count = 0usize;
        let sampler = StatsSampler::start(&temp.file, 1024 * 1024, Duration::from_millis(20), move || {
            count += 1;
            StatsLine { received: count, ..Default::default() }
        })
        .unwrap();
        wait_until(&temp.file, |c| c.lines().count() >= 3);
        // Stopping drops the writer, which flushes and joins its thread.
        sampler.stop();
        let contents = std::fs::read_to_string(&temp.file).unwrap();
        let lines: Vec<Value> = contents.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(line["received"], Value::from(index + 1));
        }
    }
}
