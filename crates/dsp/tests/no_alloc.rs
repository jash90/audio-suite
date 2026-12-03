//! Proves that `process` and the runtime setters never allocate. A counting global allocator
//! counts `alloc`, `alloc_zeroed` and `realloc`; this binary runs without the test harness, on
//! a single thread, so every counted call comes from the code under test.

use dsp::{
    BiquadParams, Equalizer, EqualizerConfig, FilterKind, GainConfig, GainStage, Limiter, LimiterConfig, StereoProcessor,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        System.alloc(layout)
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        System.alloc_zeroed(layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        System.realloc(ptr, layout, new_size)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations() -> usize {
    ALLOCATIONS.load(Ordering::SeqCst)
}

fn main() {
    const FS: f64 = 48_000.0;
    const FRAMES: usize = 256;

    // The counter works: a deliberate allocation is seen.
    let before = allocations();
    let probe: Vec<u8> = Vec::with_capacity(64);
    assert!(allocations() > before, "counting allocator is not installed");
    drop(probe);

    let mut eq = Equalizer::new(FS, EqualizerConfig::default()).unwrap();
    let mut gain = GainStage::new(FS, 0.0, GainConfig::default()).unwrap();
    let mut limiter = Limiter::new(FS, LimiterConfig { threshold_db: -3.0, ..LimiterConfig::default() }).unwrap();
    let mut buffer = vec![0.0f32; FRAMES * 2];
    let kinds = [FilterKind::Peaking, FilterKind::LowShelf, FilterKind::HighShelf, FilterKind::LowPass, FilterKind::HighPass];

    let mut limited = false;
    let mut eq_moving = false;
    let mut phase = 0.0f64;
    let start = allocations();
    for block in 0..400usize {
        // Loud enough (+6 dBFS) to keep the limiter engaged.
        for frame in buffer.as_chunks_mut::<2>().0 {
            phase += 2.0 * std::f64::consts::PI * 440.0 / FS;
            let s = (2.0 * phase.sin()) as f32;
            frame[0] = s;
            frame[1] = -s;
        }
        // Setters between blocks, while transitions are still in progress.
        if block % 10 == 0 {
            let band = (block / 10) % 16;
            let params = BiquadParams {
                kind: kinds[block / 10 % kinds.len()],
                frequency_hz: 100.0 + 37.0 * block as f64,
                q: 0.5 + (block % 7) as f64,
                gain_db: (block % 13) as f64 - 6.0,
            };
            eq.set_band(band, Some(params)).unwrap();
            eq.set_band((band + 8) % 16, None).unwrap();
            assert!(eq.set_band(99, Some(params)).is_err());
            gain.set_gain_db(-((block % 20) as f64)).unwrap();
            limiter.set_threshold_db(-1.0 - (block % 5) as f64).unwrap();
        }
        if block == 200 {
            eq.clear_bands();
            gain.set_gain_linear(1.0).unwrap();
            eq.reset();
            limiter.reset();
        }
        eq.process(&mut buffer);
        gain.process(&mut buffer);
        limiter.process(&mut buffer);
        limited |= limiter.last_gain() < 0.9;
        eq_moving |= !eq.is_settled();
    }
    let counted = allocations() - start;
    assert!(limited, "the limiter never engaged");
    assert!(eq_moving, "no equaliser transition was exercised");
    assert_eq!(counted, 0, "process or a setter allocated {counted} times");
    println!("no_alloc: 400 blocks of {FRAMES} frames with setters, 0 allocations");
}
