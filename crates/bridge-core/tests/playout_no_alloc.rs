//! `PcmFrameReader::read` allocates nothing, through every path (PCM, Opus
//! 5 ms and 20 ms, concealment, Opus PLC, crossfades), with the real jitter
//! buffer and libopus decoder. A counting global allocator; this file holds a
//! single test so no other test thread allocates meanwhile.

mod support;

use bridge_core::sim::SLOT_SAMPLES;
use bridge_core::{AudioDatagram, JitterBuffer, JitterBufferConfig, PcmFrameReader};
use serde::Deserialize;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use support::{base64_decode, OpusPlayoutDecoder};

struct Counting;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventJson {
    op: String,
    datagram: Option<String>,
    arrival_bits: Option<u64>,
    count: Option<usize>,
}

#[derive(Deserialize)]
struct ScenarioJson {
    name: String,
    events: Vec<EventJson>,
}

#[derive(Deserialize)]
struct Golden {
    playout: Vec<ScenarioJson>,
}

/// Rust-only: the realtime contract of Swift `PCMFrameReader` ("read
/// performs no allocation"), on the Swift golden scenarios' traffic.
#[test]
fn read_never_allocates() {
    let golden: Golden = serde_json::from_str(include_str!("fixtures/swift_golden.json")).unwrap();
    let mut chunk = vec![0f32; 4096];
    let mut reads = 0;
    for scenario in &golden.playout {
        // Inserts allocate (datagram decoding); only reads are measured. The
        // configs differ per scenario, but allocation does not depend on them.
        let buffer = JitterBuffer::new(JitterBufferConfig::default());
        // The first lock of a std Mutex may allocate its pthread mutex
        // lazily (macOS); take it once before the render thread does.
        let _ = buffer.playout_depth();
        let mut reader =
            PcmFrameReader::new(|p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s), OpusPlayoutDecoder::boxed());
        for event in &scenario.events {
            if event.op == "insert" {
                let bytes = base64_decode(event.datagram.as_deref().unwrap());
                let arrival = f64::from_bits(event.arrival_bits.unwrap());
                for packet in AudioDatagram::decode(&bytes).unwrap().packets() {
                    buffer.insert(&packet, arrival);
                }
            } else {
                let count = event.count.unwrap();
                COUNTING.store(true, Ordering::SeqCst);
                reader.read(&mut chunk[..count]);
                COUNTING.store(false, Ordering::SeqCst);
                reads += 1;
            }
        }
        let stats = reader.stats();
        assert!(stats.concealed_frames > 0, "{}: concealment exercised", scenario.name);
        assert_eq!(ALLOCATIONS.load(Ordering::SeqCst), 0, "{}: read allocated", scenario.name);
    }
    assert!(reads > 500, "{reads} reads");
    assert!(chunk.len() >= SLOT_SAMPLES);
}
