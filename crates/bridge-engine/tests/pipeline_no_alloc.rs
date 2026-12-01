//! `PlayoutPump::step` allocates nothing after construction, with and
//! without resampling, through losses and concealment. A counting global
//! allocator; this file holds a single test so no other test thread
//! allocates meanwhile, and only the `step` calls are counted.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use audio_io::render::render_stereo;
use audio_io::StreamCounters;
use bridge_core::sim::LossScenario;
use bridge_core::{spsc_ring, AudioDatagram, JitterBuffer, JitterBufferConfig, JitterLatencyMode};
use bridge_engine::{PlayoutPump, PumpConfig};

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

fn run(rate: u32) -> u64 {
    let scenario = LossScenario { seconds: 12.0, ..LossScenario::lan_lossy() };
    let mut arrivals = scenario.schedule().arrivals;
    arrivals.sort_by(|a, b| a.1.total_cmp(&b.1));
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let counters = Arc::new(StreamCounters::default());
    let (producer, mut consumer) = spsc_ring(PumpConfig::default().ring_capacity_samples);
    let source = {
        let buffer = Arc::clone(&buffer);
        move |p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s)
    };
    // The first lock of a std Mutex may allocate its pthread mutex lazily
    // (macOS); take the jitter buffer's once before the pump does.
    let _ = buffer.stats();
    let mut pump = PlayoutPump::new(source, None, producer, Arc::clone(&counters), rate, PumpConfig::default());
    let callback = (rate / 100) as usize;
    let mut out = vec![0.0f32; callback * 2];
    let mut scratch = vec![0.0f32; callback * 2];
    let mut next = 0;
    let mut units = 0u64;
    // 2.5 ms per iteration: a callback every 4th, the pump every one.
    for tick in 0..(scenario.seconds / 0.0025) as usize {
        let now = tick as f64 * 0.0025;
        while next < arrivals.len() && arrivals[next].1 <= now {
            if let Ok(datagram) = AudioDatagram::decode(&arrivals[next].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, now);
                }
            }
            next += 1;
        }
        COUNTING.store(true, Ordering::SeqCst);
        while pump.step() {
            units += 1;
        }
        COUNTING.store(false, Ordering::SeqCst);
        if tick % 4 == 3 {
            render_stereo(&mut out, 2, &mut consumer, &mut scratch, &counters, |x| x);
        }
    }
    units
}

#[test]
fn pump_step_does_not_allocate() {
    let passthrough = run(48_000);
    let resampled = run(44_100);
    let allocations = ALLOCATIONS.load(Ordering::SeqCst);
    assert!(passthrough > 2_000 && resampled > 2_000, "{passthrough} / {resampled} units");
    assert_eq!(allocations, 0, "allocations inside PlayoutPump::step");
}
