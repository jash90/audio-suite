//! Proves that the per-app render path never allocates, including parameter and preset changes
//! taken over inside the callback. A counting global allocator counts `alloc`, `alloc_zeroed`
//! and `realloc`; this binary runs without the test harness, on a single thread, so every
//! counted call comes from the code under test.

use app_audio::channel::TapChannel;
use app_audio::render::{write_output_buffer, AppRenderer, MAX_BLOCK_FRAMES};
use app_audio::EqPreset;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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
    // Longer than one inner block, so the block split runs too.
    const FRAMES: usize = MAX_BLOCK_FRAMES + 300;

    let before = allocations();
    let probe: Vec<u8> = Vec::with_capacity(64);
    assert!(allocations() > before, "counting allocator is not installed");
    drop(probe);

    let channel = Arc::new(TapChannel::new(1.0, EqPreset::Flat, true));
    let mut renderer = AppRenderer::new(FS, Arc::clone(&channel)).unwrap();
    let mut input = vec![0.0f32; FRAMES * 2];
    // A 4-channel interleaved device buffer and a mono one.
    let mut device = vec![0.0f32; FRAMES * 4];
    let mut mono = vec![0.0f32; FRAMES];
    let mut phase = 0.0f64;

    let start = allocations();
    for block in 0..300usize {
        for frame in input.as_chunks_mut::<2>().0 {
            phase += 2.0 * std::f64::consts::PI * 220.0 / FS;
            let s = (1.5 * phase.sin()) as f32;
            frame[0] = s;
            frame[1] = s;
        }
        if block % 7 == 0 {
            let preset = EqPreset::ALL[block / 7 % EqPreset::ALL.len()];
            channel.set_params((block % 11) as f32 / 10.0, preset);
            channel.set_output_enabled(block % 3 != 0);
        }
        renderer.render(Some((&input, 2)), FRAMES, |offset, stereo| {
            write_output_buffer(stereo, offset, &mut device, 4, 0, 4);
            write_output_buffer(stereo, offset, &mut mono, 1, 0, 1);
        });
        if block % 5 == 0 {
            renderer.render(None, FRAMES, |_, _| {});
        }
    }
    let counted = allocations() - start;
    assert_eq!(counted, 0, "the render path allocated {counted} times");
    assert!(channel.stats().nonzero_frames > 0);
    assert!(device.iter().all(|s| s.abs() <= 1.0), "the limiter holds full scale");
    println!("no_alloc: 0 allocations in 360 render calls");
}
