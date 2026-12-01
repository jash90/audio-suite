//! The device callback's playout (`render_stereo` over a `PlayoutRenderer`)
//! allocates nothing after construction, with and without resampling,
//! through losses and concealment. A counting global allocator; this file
//! holds a single test so no other test thread allocates meanwhile, and only
//! the callbacks are counted.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use audio_io::render::{render_stereo, SCRATCH_FRAMES};
use audio_io::{DeviceConfig, RenderSource, StreamCounters};
use bridge_core::sim::LossScenario;
use bridge_core::{AudioDatagram, JitterBuffer, JitterBufferConfig, JitterLatencyMode, PlayoutReaderShared};
use bridge_engine::{jitter_source, PlayoutRenderer, PlayoutShared};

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
    let shared = Arc::new(PlayoutShared::default());
    // The first lock of a std Mutex may allocate its pthread mutex lazily
    // (macOS); take the jitter buffer's once before the callback does, as
    // `ReceiverPlayout` does.
    let _ = buffer.stats();
    let mut renderer = PlayoutRenderer::new(
        jitter_source(Arc::clone(&buffer), Arc::clone(&shared)),
        None,
        Arc::clone(&shared),
        Arc::new(PlayoutReaderShared::default()),
    );
    renderer.prepare(&DeviceConfig { name: "test".into(), sample_rate: rate, channels: 2 });
    let callback = (rate / 200) as usize;
    let mut out = vec![0.0f32; callback * 2];
    let mut scratch = vec![0.0f32; SCRATCH_FRAMES * 2];
    let mut next = 0;
    // 5 ms device callbacks (`rate / 200` frames), packets in between.
    let ticks = (scenario.seconds / 0.005) as usize;
    for tick in 0..ticks {
        let now = tick as f64 * 0.005;
        while next < arrivals.len() && arrivals[next].1 <= now {
            if let Ok(datagram) = AudioDatagram::decode(&arrivals[next].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, now);
                }
            }
            next += 1;
        }
        COUNTING.store(true, Ordering::SeqCst);
        render_stereo(&mut out, 2, &mut renderer, &mut scratch, &counters, |x| x);
        COUNTING.store(false, Ordering::SeqCst);
    }
    assert_eq!(counters.underrun_frames.load(Ordering::Relaxed), 0);
    shared.pops()
}

#[test]
fn render_callback_does_not_allocate() {
    let passthrough = run(48_000);
    let downsampled = run(44_100);
    let upsampled = run(96_000);
    let allocations = ALLOCATIONS.load(Ordering::SeqCst);
    assert!(
        passthrough > 2_000 && downsampled > 2_000 && upsampled > 2_000,
        "{passthrough} / {downsampled} / {upsampled} pops"
    );
    assert_eq!(allocations, 0, "allocations inside the render callback");
}
