//! The C render entry point allocates nothing after construction: a real
//! Opus stream with losses, jitter and a mid-stream switch to PCM16, a
//! fade-out, every callback size the iOS render block can ask for,
//! callbacks larger than one internal chunk, and callbacks that find the
//! jitter buffer locked.
//!
//! The same counting allocator also covers the Rust side of a UniFFI method
//! call with primitive arguments (handle clone + method), the per-call cost
//! a Swift caller pays on top of the C function.
//!
//! A counting global allocator; this file holds a single test and starts no
//! session threads, so only the counted calls run while counting. libopus
//! is C and does not go through the Rust allocator; it is built with
//! `USE_ALLOCA` (stack scratch, see `bridge-opus`), so decode and
//! concealment do not call `malloc` either.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use bridge_core::{AudioCodec, AudioDatagram, JitterBuffer, JitterBufferConfig, JitterLatencyMode};
use suite_ffi::test_support::test_stream;
use suite_ffi::{suite_ffi_render, Renderer, CHUNK_FRAMES};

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
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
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

/// The UniFFI scaffolding of `Renderer::render_calls` and of the handle
/// clone, as the generated Swift calls them.
mod scaffolding {
    #[repr(C)]
    pub struct RustBuffer {
        pub capacity: u64,
        pub len: u64,
        pub data: *mut u8,
    }

    #[repr(C)]
    pub struct RustCallStatus {
        pub code: i8,
        pub error_buf: RustBuffer,
    }

    impl Default for RustCallStatus {
        fn default() -> Self {
            Self { code: 0, error_buf: RustBuffer { capacity: 0, len: 0, data: std::ptr::null_mut() } }
        }
    }

    extern "C" {
        pub fn uniffi_suite_ffi_fn_clone_renderer(handle: u64, status: *mut RustCallStatus) -> u64;
        pub fn uniffi_suite_ffi_fn_method_renderer_render_calls(handle: u64, status: *mut RustCallStatus) -> u64;
    }
}

/// Deterministic loss (~3 %) and jitter (0–12 ms) over the arrival times.
fn arrivals(datagrams: Vec<Vec<u8>>) -> Vec<(Vec<u8>, f64)> {
    let mut state = 0x1234_5678u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let mut out: Vec<(Vec<u8>, f64)> = datagrams
        .into_iter()
        .enumerate()
        .filter_map(|(i, datagram)| {
            let roll = next();
            (roll % 100 >= 3).then(|| (datagram, i as f64 * 0.005 + f64::from(next() % 13) / 1000.0))
        })
        .collect();
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

#[test]
fn c_render_and_uniffi_scalar_calls_do_not_allocate() {
    // 8 s: 5 s Opus, then PCM16.
    let schedule = arrivals(test_stream(1_600, 1_000));
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let renderer = Arc::new(Renderer::new(Arc::clone(&buffer)));
    let handle = renderer.render_handle();
    // The foreign side owns one strong reference, as after a UniFFI return.
    let foreign = Arc::into_raw(Arc::clone(&renderer)) as u64;
    let mut left = vec![0.0f32; CHUNK_FRAMES * 4];
    let mut right = vec![0.0f32; CHUNK_FRAMES * 4];
    // Callback sizes: iOS 5 ms (240), the usual quanta, odd sizes, and more
    // than one chunk.
    let sizes = [240usize, 256, 128, 512, 471, 1024, 2049, 64];
    let mut now = 0.0;
    let mut next = 0;
    let mut loud = 0usize;
    let mut tick = 0usize;
    while next < schedule.len() || now < 8.5 {
        let frames = sizes[tick % sizes.len()];
        tick += 1;
        while next < schedule.len() && schedule[next].1 <= now {
            if let Ok(datagram) = AudioDatagram::decode(&schedule[next].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, now);
                }
            }
            next += 1;
        }
        if tick == 600 {
            renderer.begin_fade_out();
        }
        let interleaved = tick.is_multiple_of(5);
        // Every 7th callback finds the jitter buffer locked (an `insert` on a
        // preempted network thread): the give-up path must not allocate either.
        let held = tick.is_multiple_of(7).then(|| buffer.hold_playout_lock_for_test());
        COUNTING.store(true, Ordering::SeqCst);
        let written = unsafe {
            if interleaved {
                suite_ffi_render(handle, left.as_mut_ptr(), std::ptr::null_mut(), (frames / 2) as u32)
            } else {
                suite_ffi_render(handle, left.as_mut_ptr(), right.as_mut_ptr(), frames as u32)
            }
        };
        let mut status = scaffolding::RustCallStatus::default();
        let calls = unsafe {
            let cloned = scaffolding::uniffi_suite_ffi_fn_clone_renderer(foreign, &mut status);
            scaffolding::uniffi_suite_ffi_fn_method_renderer_render_calls(cloned, &mut status)
        };
        COUNTING.store(false, Ordering::SeqCst);
        drop(held);
        assert_eq!(status.code, 0);
        assert_eq!(calls, tick as u64);
        assert_eq!(written as usize, if interleaved { frames / 2 } else { frames });
        if !interleaved {
            loud += left[..frames].iter().filter(|s| s.abs() > 0.3).count();
        }
        now += f64::from(written) / 48_000.0;
    }
    drop(unsafe { Arc::from_raw(foreign as *const Renderer) });

    let concealment = renderer.reader_shared().stats();
    let stats = buffer.stats();
    println!("ticks {tick} loud {loud} stats {stats:?} concealment {concealment:?}");
    assert_eq!(renderer.reader_shared().stream().map(|s| s.codec), Some(AudioCodec::Pcm16));
    assert!(stats.played > 1_200, "played {}", stats.played);
    assert!(concealment.concealments > 0, "the losses were concealed: {concealment:?}");
    assert!(loud > 48_000, "too little audio: {loud}");
    assert!(renderer.playout_shared().contended_pops() > 100, "the locked callbacks gave up");
    assert_eq!(ALLOCATIONS.load(Ordering::SeqCst), 0, "allocations inside the render path");
}
