//! The render path: what the app's audio callback calls.
//!
//! iOS keeps `AVAudioSession` and `AVAudioEngine` in Swift. Its
//! `AVAudioSourceNode` render block calls [`suite_ffi_render`] with the
//! node's buffers, exactly where `AudioOutput.swift` reads `PCMFrameReader`
//! today. That is the M2 design (the device callback pulls the playout
//! reader, no ring and no pump thread), with Swift owning the callback.
//!
//! # Why a plain C function next to UniFFI
//!
//! UniFFI has no buffer-pointer argument type: a `Vec<f32>` crosses as a
//! serialized `RustBuffer` (an allocation and a copy per call), and every
//! object method call clones and releases the object handle around the
//! call. The render block needs neither, so [`suite_ffi_render`] is an
//! `extern "C"` function declared in `include/suite_ffi_render.h`. It takes
//! the raw handle from [`Renderer::handle`]; the UniFFI [`Renderer`] object
//! keeps the memory alive and carries every non-realtime operation.
//!
//! # Realtime contract
//!
//! [`suite_ffi_render`] allocates nothing, makes no syscalls (on Apple,
//! `Instant::now` is `mach_absolute_time`), and never waits on a lock:
//! - the jitter buffer's state lock is only tried
//!   ([`bridge_engine::try_jitter_source`]: `try_lock`, a bounded spin of
//!   under 10 µs, no syscall). When the UDP thread's `insert` or a stats
//!   read holds it longer (a preempted thread), the reader conceals that one
//!   5 ms slot and [`PlayoutShared::contended_pops`] counts it; the audio
//!   thread never sleeps on a pthread mutex and cannot inherit a lower
//!   priority thread's preemption. Opus decodes with no lock held;
//! - the renderer's own state is guarded by an atomic flag, not a mutex. The
//!   control thread ([`Renderer::restart`]) spins on the flag; the render
//!   thread only tries it once and writes silence if it is taken
//!   ([`RenderCounters::contended`]), so a restart racing a callback costs
//!   one silent buffer, never a blocked audio thread;
//! - debug builds check it: the callback runs inside a
//!   [`bridge_core::realtime::RealtimeScope`], and the jitter buffer's (and
//!   this crate's) blocking lock helpers assert they are not called in one.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use audio_io::StreamCounters;
use bridge_core::realtime::RealtimeScope;
use bridge_core::{AudioFormat, JitterBuffer, PlayoutReaderShared, PlayoutSlot};
use bridge_engine::{try_jitter_source, OpusPlayoutDecoder, PlayoutRenderer, PlayoutShared};

/// Frames rendered per inner step; larger callbacks loop (any frame count is
/// served, as in Swift `PCMFrameReader`).
pub const CHUNK_FRAMES: usize = 1024;

/// Fade step per frame of [`Renderer::begin_fade_out`]: 10 ms at 48 kHz
/// (Swift `RenderContext.fadeStep`).
const FADE_STEP: f32 = 1.0 / 480.0;

type SlotSource = Box<dyn FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot + Send>;

/// State only the thread holding [`Renderer::busy`] touches.
struct RenderState {
    renderer: PlayoutRenderer<SlotSource>,
    /// Interleaved stereo scratch of one chunk.
    scratch: Box<[f32]>,
    /// Current output gain of the fade (Swift `RenderContext.outputGain`).
    fade_gain: f32,
}

/// Counters of the render path (relaxed atomics, readable from any thread).
#[derive(Debug, Default)]
pub struct RenderCounters {
    /// Callbacks that found the renderer busy (a restart in progress) and
    /// wrote silence.
    pub contended: AtomicU64,
    /// Calls with a null handle or buffer, or zero frames.
    pub rejected: AtomicU64,
}

/// The playout renderer of a session, 48 kHz stereo `f32` (the render format
/// of the iOS source node; `AVAudioEngine` converts to the hardware).
///
/// Keep this object alive for as long as the audio callback may call
/// [`suite_ffi_render`] with its [`Renderer::handle`].
#[derive(uniffi::Object)]
pub struct Renderer {
    busy: AtomicBool,
    state: UnsafeCell<RenderState>,
    fade_out: AtomicBool,
    buffer: Arc<JitterBuffer>,
    shared: Arc<PlayoutShared>,
    reader: Arc<PlayoutReaderShared>,
    stream: Arc<StreamCounters>,
    counters: RenderCounters,
    /// What the app reports about its output (f64 bits, ms).
    io_buffer_ms: AtomicU64,
    output_latency_ms: AtomicU64,
}

// SAFETY: `state` is only accessed by the thread that won the `busy` flag
// (acquire on taking it, release on giving it back); every other field is
// atomic or `Sync` itself.
unsafe impl Sync for Renderer {}
unsafe impl Send for Renderer {}

impl Renderer {
    /// A renderer over `buffer` with the Opus decoder, set up so the first
    /// callback allocates nothing.
    pub fn new(buffer: Arc<JitterBuffer>) -> Self {
        // The first lock of a std Mutex may allocate its pthread mutex lazily
        // (macOS); take the jitter buffer's here, not in the callback.
        let _ = buffer.stats();
        let shared = Arc::new(PlayoutShared::default());
        let reader = Arc::new(PlayoutReaderShared::default());
        let source: SlotSource = Box::new(try_jitter_source(Arc::clone(&buffer), Arc::clone(&shared)));
        let renderer =
            PlayoutRenderer::new(source, OpusPlayoutDecoder::boxed(), Arc::clone(&shared), Arc::clone(&reader));
        Self {
            busy: AtomicBool::new(false),
            state: UnsafeCell::new(RenderState {
                renderer,
                scratch: vec![0.0; CHUNK_FRAMES * 2].into_boxed_slice(),
                fade_gain: 1.0,
            }),
            fade_out: AtomicBool::new(false),
            buffer,
            shared,
            reader,
            stream: Arc::new(StreamCounters::default()),
            counters: RenderCounters::default(),
            io_buffer_ms: AtomicU64::new(0f64.to_bits()),
            output_latency_ms: AtomicU64::new(0f64.to_bits()),
        }
    }

    /// Callback counters and timing (callbacks, frames, longest render and
    /// gap), as on the desktop sink.
    pub fn stream_counters(&self) -> &StreamCounters {
        &self.stream
    }

    pub fn render_counters(&self) -> &RenderCounters {
        &self.counters
    }

    pub fn playout_shared(&self) -> &PlayoutShared {
        &self.shared
    }

    pub fn reader_shared(&self) -> &PlayoutReaderShared {
        &self.reader
    }

    pub(crate) fn reported_io_buffer_ms(&self) -> f64 {
        f64::from_bits(self.io_buffer_ms.load(Ordering::Relaxed))
    }

    pub(crate) fn reported_output_latency_ms(&self) -> f64 {
        f64::from_bits(self.output_latency_ms.load(Ordering::Relaxed))
    }

    /// Takes the state from a non-realtime thread, waiting for a running
    /// callback to finish (a few ms at most).
    fn with_state<R>(&self, f: impl FnOnce(&mut RenderState) -> R) -> R {
        while self.busy.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            std::thread::yield_now();
        }
        // SAFETY: the flag is ours until the store below.
        let result = f(unsafe { &mut *self.state.get() });
        self.busy.store(false, Ordering::Release);
        result
    }

    /// Fills `frames` frames: `left` and `right` deinterleaved, or `left`
    /// interleaved (`2 × frames` samples) when `right` is `None`. Realtime.
    pub fn render(&self, left: &mut [f32], mut right: Option<&mut [f32]>, frames: usize) {
        let _realtime = RealtimeScope::enter();
        let started = Instant::now();
        let gap = self.stream.mark_callback_start(started);
        self.stream.callbacks.fetch_add(1, Ordering::Relaxed);
        if self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            self.counters.contended.fetch_add(1, Ordering::Relaxed);
            left.fill(0.0);
            if let Some(right) = right {
                right.fill(0.0);
            }
            return;
        }
        // SAFETY: we hold the flag until the store below.
        let state = unsafe { &mut *self.state.get() };
        let fading = self.fade_out.load(Ordering::Relaxed);
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(CHUNK_FRAMES);
            let chunk = &mut state.scratch[..n * 2];
            state.renderer.fill(chunk);
            if fading || state.fade_gain < 1.0 {
                let goal = if fading { 0.0 } else { 1.0 };
                let mut gain = state.fade_gain;
                for pair in chunk.as_chunks_mut::<2>().0 {
                    gain = if goal < gain { (gain - FADE_STEP).max(goal) } else { (gain + FADE_STEP).min(goal) };
                    pair[0] *= gain;
                    pair[1] *= gain;
                }
                state.fade_gain = gain;
            }
            match right.as_deref_mut() {
                Some(right) => {
                    for (i, pair) in chunk.as_chunks::<2>().0.iter().enumerate() {
                        left[done + i] = pair[0];
                        right[done + i] = pair[1];
                    }
                }
                None => left[done * 2..(done + n) * 2].copy_from_slice(chunk),
            }
            done += n;
        }
        self.busy.store(false, Ordering::Release);
        self.stream.frames_played.fetch_add(frames as u64, Ordering::Relaxed);
        self.stream.last_callback_frames.store(frames as u64, Ordering::Relaxed);
        self.stream.record_timing(started.elapsed(), gap);
    }
}

#[uniffi::export]
impl Renderer {
    /// The value to pass as `handle` to [`suite_ffi_render`]. Valid while
    /// this object is alive.
    pub fn render_handle(&self) -> u64 {
        self as *const Renderer as u64
    }

    /// A fresh run, before the app (re)starts its audio engine (Swift
    /// `AudioOutput.start`): drops buffered audio, re-arms the reader (the
    /// next audio fades in) and clears the fade-out.
    pub fn restart(&self) {
        self.buffer.reset();
        self.with_state(|state| {
            state.renderer.reset_reader();
            state.fade_gain = 1.0;
        });
        self.fade_out.store(false, Ordering::Relaxed);
    }

    /// Ramps the output to silence within 10 ms and keeps it there until
    /// [`Renderer::restart`] (before tearing the engine down).
    pub fn begin_fade_out(&self) {
        self.fade_out.store(true, Ordering::Relaxed);
    }

    /// The output terms of the latency readout, as the app sees them:
    /// `ioBufferDuration` and `outputLatency` of the session (iOS), in ms.
    pub fn set_output_latency(&self, io_buffer_ms: f64, output_latency_ms: f64) {
        let clean = |v: f64| if v.is_finite() && v >= 0.0 { v } else { 0.0 };
        self.io_buffer_ms.store(clean(io_buffer_ms).to_bits(), Ordering::Relaxed);
        self.output_latency_ms.store(clean(output_latency_ms).to_bits(), Ordering::Relaxed);
    }

    /// Render callbacks served since creation (the watchdog's input).
    pub fn render_calls(&self) -> u64 {
        self.stream.callbacks.load(Ordering::Relaxed)
    }

    /// The fraction of the playout frame being played (0..<1), part of the
    /// buffer readout.
    pub fn partially_played_frames(&self) -> f64 {
        self.reader.partially_played_frames()
    }

    /// The sample rate the render function produces.
    pub fn sample_rate(&self) -> u32 {
        AudioFormat::SAMPLE_RATE as u32
    }
}

/// Fills an audio buffer from the renderer behind `handle`
/// ([`Renderer::handle`]), 48 kHz stereo `f32`.
///
/// - `left` and `right`: one buffer per channel, `frames` samples each
///   (deinterleaved, the `AVAudioSourceNode` layout). With `right` null,
///   `left` is interleaved stereo of `2 × frames` samples.
/// - Returns the frames written: `frames`, or 0 when `handle` or `left` is
///   null or `frames` is 0 (with a null handle the buffers are zeroed).
///
/// Realtime-safe: no allocation, no syscalls, never blocks (see the module
/// docs).
///
/// # Safety
/// `handle` must come from a live [`Renderer`]; `left` (and `right` when not
/// null) must be valid for writes of the sizes above and must not overlap.
/// Calls for one handle must not run concurrently with each other.
#[no_mangle]
pub unsafe extern "C" fn suite_ffi_render(handle: u64, left: *mut f32, right: *mut f32, frames: u32) -> u32 {
    let frames = frames as usize;
    if left.is_null() || frames == 0 {
        return 0;
    }
    let interleaved = right.is_null();
    let left = std::slice::from_raw_parts_mut(left, if interleaved { frames * 2 } else { frames });
    let mut right = (!interleaved).then(|| std::slice::from_raw_parts_mut(right, frames));
    let renderer = handle as *const Renderer;
    if renderer.is_null() {
        left.fill(0.0);
        if let Some(right) = right.as_deref_mut() {
            right.fill(0.0);
        }
        return 0;
    }
    (*renderer).render(left, right, frames);
    frames as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::{AudioCodec, AudioPacket, JitterBufferConfig, JitterLatencyMode};

    fn renderer() -> (Arc<JitterBuffer>, Renderer) {
        let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low)));
        let renderer = Renderer::new(Arc::clone(&buffer));
        (buffer, renderer)
    }

    /// Feeds `count` frames of a constant PCM16 value.
    fn feed(buffer: &JitterBuffer, count: u32, value: i16) {
        let payload: Vec<u8> = std::iter::repeat_n(value.to_le_bytes(), 480).flatten().collect();
        for sequence in 0..count {
            let packet = AudioPacket::new(AudioCodec::Pcm16, sequence, u64::from(sequence) * 240, payload.clone());
            buffer.insert(&packet, f64::from(sequence) * 0.005);
        }
    }

    fn render(renderer: &Renderer, frames: usize) -> (Vec<f32>, Vec<f32>) {
        let mut left = vec![1.0; frames];
        let mut right = vec![1.0; frames];
        let written =
            unsafe { suite_ffi_render(renderer.render_handle(), left.as_mut_ptr(), right.as_mut_ptr(), frames as u32) };
        assert_eq!(written as usize, frames);
        (left, right)
    }

    #[test]
    fn null_arguments_are_rejected_without_touching_memory() {
        let mut out = vec![1.0f32; 8];
        assert_eq!(unsafe { suite_ffi_render(0, out.as_mut_ptr(), std::ptr::null_mut(), 4) }, 0);
        assert!(out.iter().all(|&s| s == 0.0), "null handle zeroes the buffer");
        let (_, renderer) = renderer();
        assert_eq!(
            unsafe { suite_ffi_render(renderer.render_handle(), std::ptr::null_mut(), std::ptr::null_mut(), 4,) },
            0
        );
        assert_eq!(
            unsafe { suite_ffi_render(renderer.render_handle(), out.as_mut_ptr(), std::ptr::null_mut(), 0,) },
            0
        );
    }

    #[test]
    fn empty_buffer_renders_silence_of_any_size() {
        let (_, renderer) = renderer();
        for frames in [1, 7, 256, CHUNK_FRAMES, CHUNK_FRAMES * 3 + 5] {
            let (left, right) = render(&renderer, frames);
            assert!(left.iter().chain(&right).all(|&s| s == 0.0));
        }
        assert_eq!(renderer.render_calls(), 5);
    }

    #[test]
    fn audio_reaches_both_layouts() {
        let (buffer, renderer) = renderer();
        feed(&buffer, 60, 16_384);
        // Deinterleaved: let the buffer start playing, then expect signal.
        let mut loud = 0;
        for _ in 0..40 {
            let (left, right) = render(&renderer, 240);
            loud += left.iter().zip(&right).filter(|(l, r)| **l > 0.4 && **r > 0.4).count();
        }
        assert!(loud > 1_000, "only {loud} loud frames");
        // Interleaved into one buffer.
        let mut interleaved = vec![0.0f32; 480];
        let written =
            unsafe { suite_ffi_render(renderer.render_handle(), interleaved.as_mut_ptr(), std::ptr::null_mut(), 240) };
        assert_eq!(written, 240);
        assert_eq!(renderer.stream_counters().snapshot().frames_played, 40 * 240 + 240);
    }

    /// Inserts packet `sequence` (a constant PCM16 level) arriving at its
    /// own time, as a sender in real time would.
    fn feed_one(buffer: &JitterBuffer, sequence: u32) {
        let payload: Vec<u8> = std::iter::repeat_n(16_384i16.to_le_bytes(), 480).flatten().collect();
        let packet = AudioPacket::new(AudioCodec::Pcm16, sequence, u64::from(sequence) * 240, payload);
        buffer.insert(&packet, f64::from(sequence) * 0.005);
    }

    #[test]
    fn fade_out_reaches_silence_in_10_ms_and_restart_clears_it() {
        let (buffer, renderer) = renderer();
        for sequence in 0..40 {
            feed_one(&buffer, sequence);
            render(&renderer, 240);
        }
        feed_one(&buffer, 40);
        feed_one(&buffer, 41);
        renderer.begin_fade_out();
        let (left, _) = render(&renderer, 480);
        assert!(left[0] > 0.4, "fade starts from full level: {} {:?}", left[0], buffer.stats());
        assert!(left[240] < left[0] && left[240] > 0.0, "ramps down");
        assert_eq!(left[479], 0.0, "silent after 480 frames");
        feed_one(&buffer, 42);
        let (left, _) = render(&renderer, 240);
        assert!(left.iter().all(|&s| s == 0.0), "stays silent");
        renderer.restart();
        assert_eq!(buffer.stats().depth_frames, 0, "restart drops buffered audio");
        let mut loud = false;
        for sequence in 100..160 {
            feed_one(&buffer, sequence);
            loud |= render(&renderer, 240).0.iter().any(|&s| s > 0.4);
        }
        assert!(loud, "audio again after restart");
    }

    #[test]
    fn a_busy_renderer_writes_silence_instead_of_waiting() {
        let (buffer, renderer) = renderer();
        feed(&buffer, 60, 16_384);
        renderer.busy.store(true, Ordering::SeqCst);
        let (left, right) = render(&renderer, 240);
        assert!(left.iter().chain(&right).all(|&s| s == 0.0));
        assert_eq!(renderer.render_counters().contended.load(Ordering::Relaxed), 1);
        renderer.busy.store(false, Ordering::SeqCst);
    }

    #[test]
    fn restart_waits_for_a_running_callback() {
        let (buffer, renderer) = renderer();
        let renderer = Arc::new(renderer);
        feed(&buffer, 400, 8_000);
        let audio = {
            let renderer = Arc::clone(&renderer);
            std::thread::spawn(move || {
                for _ in 0..2_000 {
                    render(&renderer, 128);
                }
            })
        };
        for _ in 0..200 {
            renderer.restart();
        }
        audio.join().unwrap();
        assert_eq!(renderer.render_calls(), 2_000);
    }

    /// Runs `callbacks` callbacks of `frames` on a helper thread while this
    /// thread holds the jitter buffer's playout lock, and returns the left
    /// channel. A render that waited for the lock would never answer, so the
    /// timeout turns that regression into a failure instead of a hang.
    fn render_while_locked(
        buffer: &JitterBuffer,
        renderer: &Arc<Renderer>,
        frames: usize,
        callbacks: usize,
    ) -> Vec<f32> {
        let held = buffer.hold_playout_lock_for_test();
        let (sent, received) = std::sync::mpsc::channel();
        let worker = {
            let renderer = Arc::clone(renderer);
            std::thread::spawn(move || {
                for _ in 0..callbacks {
                    let mut left = vec![1.0f32; frames];
                    let mut right = vec![1.0f32; frames];
                    renderer.render(&mut left, Some(&mut right), frames);
                    if sent.send(left).is_err() {
                        return;
                    }
                }
            })
        };
        let mut out = Vec::new();
        for _ in 0..callbacks {
            out.extend(
                received
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("the render callback waited for the jitter buffer's lock"),
            );
        }
        drop(held);
        worker.join().unwrap();
        out
    }

    fn contended_pops(renderer: &Renderer) -> u64 {
        renderer.playout_shared().contended_pops()
    }

    #[test]
    fn a_held_jitter_lock_conceals_instead_of_waiting_and_adds_no_latency() {
        let (buffer, renderer) = renderer();
        let renderer = Arc::new(renderer);
        // A real-time sender: one packet per 5 ms callback.
        for sequence in 0..40 {
            feed_one(&buffer, sequence);
            render(&renderer, 240);
        }
        feed_one(&buffer, 40);
        assert!(render(&renderer, 240).0.iter().all(|&s| s > 0.4), "playing before the lock is taken");
        let depth = buffer.playout_depth().0;
        // One 240-frame callback pulls one 5 ms slot. The network thread
        // waits for the lock meanwhile, so its four packets land afterwards.
        let locked = render_while_locked(&buffer, &renderer, 240, 4);
        assert_eq!(contended_pops(&renderer), 4, "every slot of the locked callbacks gave up");
        assert_eq!(buffer.playout_depth().0, depth, "nothing was popped while locked");
        assert!(locked[0] > 0.0, "the first concealed slot continues the audio (no hard cut)");
        assert!(locked.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert_eq!(renderer.render_counters().contended.load(Ordering::Relaxed), 0, "the renderer itself was free");
        for sequence in 41..45 {
            feed_one(&buffer, sequence);
        }
        // The lock is free again: the four late frames are dropped at the
        // next pop, the depth (latency) is back where it was, audio plays on.
        let mut loud = 0;
        for sequence in 45..85 {
            feed_one(&buffer, sequence);
            loud += render(&renderer, 240).0.iter().filter(|&&s| s > 0.4).count();
            if sequence == 45 {
                assert_eq!(buffer.playout_depth().0, depth, "no latency left from the missed pops");
            }
        }
        assert_eq!(renderer.playout_shared().caught_up_pops(), 4);
        assert_eq!(buffer.playout_depth().0, depth);
        assert!(loud > 30 * 240, "audio recovers after the lock is released: {loud}");
        assert_eq!(contended_pops(&renderer), 4);
    }

    /// A real-time 20 ms Opus sender (WAN profile): one four-slot frame per
    /// four 5 ms callbacks.
    struct Opus20 {
        buffer: Arc<JitterBuffer>,
        encoder: bridge_opus::Encoder,
        group: u32,
        tick: usize,
    }

    impl Opus20 {
        fn feed_if_due(&mut self) {
            if self.tick.is_multiple_of(4) {
                let pcm: Vec<f32> = (0..960)
                    .flat_map(|i| {
                        let n = f64::from(self.group * 960 + i);
                        let v = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * n / 48_000.0).sin()) as f32;
                        [v, v]
                    })
                    .collect();
                let payload = self.encoder.encode_frames(&pcm, 960).unwrap().to_vec();
                let sequence = self.group * 4;
                let mut packet = AudioPacket::new(AudioCodec::Opus, sequence, u64::from(sequence) * 240, payload);
                packet.frame_slots = 4;
                self.buffer.insert(&packet, f64::from(self.group) * 0.02);
                self.group += 1;
            }
            self.tick += 1;
        }

        /// One 5 ms callback; returns its peak level.
        fn step(&mut self, renderer: &Renderer) -> f32 {
            self.feed_if_due();
            render(renderer, 240).0.iter().map(|s| s.abs()).fold(0.0, f32::max)
        }
    }

    #[test]
    fn opus_20_ms_frames_recover_from_a_locked_slot_in_any_part() {
        use bridge_proto::quality::StreamProfileExt;
        let buffer = Arc::new(JitterBuffer::new(bridge_core::StreamProfile::Wan.jitter_config(JitterLatencyMode::Low)));
        let renderer = Arc::new(Renderer::new(Arc::clone(&buffer)));
        let mut sender = Opus20 {
            buffer: Arc::clone(&buffer),
            encoder: bridge_opus::Encoder::new(128_000).unwrap(),
            group: 0,
            tick: 0,
        };
        for _ in 0..200 {
            sender.step(&renderer);
        }
        assert!(sender.step(&renderer) > 0.3, "Opus is playing");
        // Lock one callback at a time, each when the slot it pulls is the
        // next part of a 20 ms frame, so every part 0..3 is missed once. The
        // slot a callback pulls is the oldest buffered one (frames are
        // buffered in order and none is lost).
        for part in 0..4u32 {
            for _ in 0..20 {
                sender.step(&renderer);
            }
            let mut waited = 0;
            loop {
                sender.feed_if_due();
                let next = sender.group * 4 - buffer.playout_depth().0 as u32;
                if next % 4 == part {
                    render_while_locked(&buffer, &renderer, 240, 1);
                    break;
                }
                render(&renderer, 240);
                waited += 1;
                assert!(waited < 16, "part {part} never came up");
            }
            let after: Vec<f32> = (0..40).map(|_| sender.step(&renderer)).collect();
            assert!(
                after[after.len() - 10..].iter().all(|&peak| peak > 0.3),
                "audio recovers after a locked slot in part {part}: {after:?}"
            );
        }
        assert_eq!(contended_pops(&renderer), 4);
        assert_eq!(renderer.reader_shared().stats().decode_errors, 0);
    }

    #[test]
    fn catching_up_never_drops_the_first_part_of_a_20_ms_frame() {
        use bridge_proto::quality::StreamProfileExt;
        let buffer = Arc::new(JitterBuffer::new(bridge_core::StreamProfile::Wan.jitter_config(JitterLatencyMode::Low)));
        let renderer = Arc::new(Renderer::new(Arc::clone(&buffer)));
        let mut sender = Opus20 {
            buffer: Arc::clone(&buffer),
            encoder: bridge_opus::Encoder::new(128_000).unwrap(),
            group: 0,
            tick: 0,
        };
        // Real time, then a burst of eight frames (a Wi-Fi power-save
        // flush): the buffer plays well above its target.
        for _ in 0..200 {
            sender.step(&renderer);
        }
        for _ in 0..8 {
            sender.tick = 0;
            sender.feed_if_due();
        }
        // Miss exactly the slot that starts a frame (part 0).
        let mut waited = 0;
        loop {
            let (depth, target) = buffer.playout_depth();
            let next = sender.group * 4 - depth as u32;
            if next.is_multiple_of(4) {
                assert!(depth > target + 4, "above the target when the slot is missed: {depth} / {target}");
                render_while_locked(&buffer, &renderer, 240, 1);
                break;
            }
            render(&renderer, 240);
            waited += 1;
            assert!(waited < 8, "no frame start came up");
        }
        let errors_before = renderer.reader_shared().stats().decode_errors;
        for _ in 0..12 {
            render(&renderer, 240);
        }
        assert_eq!(renderer.reader_shared().stats().decode_errors, errors_before, "parts 1-3 still decode");
        assert_eq!(renderer.playout_shared().caught_up_pops(), 1, "a later part was dropped instead");
    }

    #[test]
    fn the_render_path_takes_no_blocking_lock() {
        let (buffer, renderer) = renderer();
        // In a debug build every blocking lock on the path below asserts it
        // is outside the render callback's RealtimeScope. Make sure that
        // check is live here, then drive audio, a fade and a restart through
        // `Renderer::render` (a panic there unwinds into the test).
        if cfg!(debug_assertions) {
            let scope = RealtimeScope::enter();
            let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| buffer.stats()));
            drop(scope);
            assert!(probe.is_err(), "a blocking lock inside the scope must panic");
        }
        let mut left = vec![0.0f32; 512];
        let mut right = vec![0.0f32; 512];
        for sequence in 0..120 {
            feed_one(&buffer, sequence);
            if sequence == 80 {
                renderer.begin_fade_out();
            }
            if sequence == 100 {
                renderer.restart();
            }
            renderer.render(&mut left, Some(&mut right), 240);
            renderer.render(&mut left, None, 256);
        }
        assert_eq!(renderer.render_calls(), 240);
        assert!(!bridge_core::realtime::in_realtime_scope(), "the scope ends with the callback");
    }

    #[test]
    fn render_never_waits_while_other_threads_hammer_the_buffer() {
        let (buffer, renderer) = renderer();
        let renderer = Arc::new(renderer);
        let stop = Arc::new(AtomicBool::new(false));
        let mut helpers = Vec::new();
        {
            // A network thread far faster than real time, and a stats reader.
            let (buffer, stop) = (Arc::clone(&buffer), Arc::clone(&stop));
            helpers.push(std::thread::spawn(move || {
                let mut sequence = 0u32;
                while !stop.load(Ordering::Relaxed) {
                    feed_one(&buffer, sequence);
                    sequence = sequence.wrapping_add(1);
                }
            }));
        }
        {
            let (buffer, stop) = (Arc::clone(&buffer), Arc::clone(&stop));
            helpers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::black_box(buffer.stats());
                }
            }));
        }
        const CALLBACKS: usize = 4_000;
        let (sent, received) = std::sync::mpsc::channel();
        let worker = {
            let renderer = Arc::clone(&renderer);
            std::thread::spawn(move || {
                let mut left = vec![0.0f32; 240];
                let mut right = vec![0.0f32; 240];
                for _ in 0..CALLBACKS {
                    renderer.render(&mut left, Some(&mut right), 240);
                }
                let _ = sent.send(());
            })
        };
        let finished = received.recv_timeout(std::time::Duration::from_secs(60));
        stop.store(true, Ordering::Relaxed);
        for helper in helpers {
            helper.join().unwrap();
        }
        finished.expect("the render thread stalled");
        worker.join().unwrap();
        let shared = renderer.playout_shared();
        println!(
            "{CALLBACKS} callbacks under contention: {} pops, {} contended",
            shared.pops(),
            shared.contended_pops()
        );
        // One slot per 240-frame callback: each was popped or gave up.
        assert_eq!(shared.pops() + shared.contended_pops(), CALLBACKS as u64);
    }

    #[test]
    fn output_latency_ignores_garbage() {
        let (_, renderer) = renderer();
        renderer.set_output_latency(5.3, f64::NAN);
        assert_eq!(renderer.reported_io_buffer_ms(), 5.3);
        assert_eq!(renderer.reported_output_latency_ms(), 0.0);
        assert_eq!(renderer.sample_rate(), 48_000);
    }
}
