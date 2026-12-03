//! The driver's microphone devices, from CoreAudio (raw FFI, like
//! `bt-idle`'s `macos_input`): port of the Swift sender's `BridgeDevice`
//! mic queries and `MicFeeder` IO.
//!
//! - "iPhone Mic (Mac Audio Bridge)" ([`MIC_DEVICE_UID`]): the input a call
//!   app opens. [`DeviceWatcher`] reports when its
//!   `kAudioDevicePropertyDeviceIsRunningSomewhere` or the device list
//!   changes; [`is_running_somewhere`] reads it.
//! - "Mac Audio Bridge Mic Feed" ([`MIC_FEED_DEVICE_UID`]): a HIDDEN output
//!   (48 kHz mono Float32) that loops back into the mic. It is not in the
//!   device lists (cpal cannot open it), so it is found by UID and played
//!   through an IOProc ([`FeedOutput`]).
//!
//! The listeners only set a flag; the owner re-reads the properties. The HAL
//! notifies on its own thread (NULL run loop, set once), otherwise a
//! command-line process without a running main run loop would never hear.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use crate::macos_core_audio::{
    fourcc, AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectRemovePropertyListener,
    AudioObjectSetPropertyData, CFRelease, PropertyAddress, ELEMENT_MAIN, SCOPE_GLOBAL, SEL_DEVICES, SEL_RUN_LOOP,
    SYSTEM_OBJECT, UTF8,
};
use crate::render::spread_mono;

/// "iPhone Mic (Mac Audio Bridge)".
pub const MIC_DEVICE_UID: &str = "dev.jash90.MacAudioBridge.Mic";
/// "Mac Audio Bridge Mic Feed" (hidden).
pub const MIC_FEED_DEVICE_UID: &str = "dev.jash90.MacAudioBridge.MicFeed";
/// The driver's mic format.
pub const MIC_SAMPLE_RATE: f64 = 48_000.0;

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

type IoProc = extern "C" fn(
    u32,
    *const c_void,
    *const AudioBufferList,
    *const c_void,
    *mut AudioBufferList,
    *const c_void,
    *mut c_void,
) -> i32;
/// `AudioDeviceIOProcID` (an opaque function pointer).
type IoProcId = *mut c_void;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioDeviceCreateIOProcID(device: u32, proc_: IoProc, client: *mut c_void, id: *mut IoProcId) -> i32;
    fn AudioDeviceDestroyIOProcID(device: u32, id: IoProcId) -> i32;
    fn AudioDeviceStart(device: u32, id: IoProcId) -> i32;
    fn AudioDeviceStop(device: u32, id: IoProcId) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithBytes(
        allocator: *const c_void,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> *const c_void;
}

const UNKNOWN_OBJECT: u32 = 0;
const SEL_TRANSLATE_UID: u32 = fourcc(b"uidd");
const SEL_RUNNING_SOMEWHERE: u32 = fourcc(b"gone");
const SEL_BUFFER_FRAME_SIZE: u32 = fourcc(b"fsiz");
const SEL_NOMINAL_RATE: u32 = fourcc(b"nsrt");

fn addr(selector: u32) -> PropertyAddress {
    PropertyAddress { selector, scope: SCOPE_GLOBAL, element: ELEMENT_MAIN }
}

/// The device with `uid`, hidden devices included
/// (`kAudioHardwarePropertyTranslateUIDToDevice`).
pub fn device_id(uid: &str) -> Option<u32> {
    // SAFETY: valid UTF-8 bytes and length; a null result is checked.
    let string = unsafe { CFStringCreateWithBytes(std::ptr::null(), uid.as_ptr(), uid.len() as isize, UTF8, 0) };
    if string.is_null() {
        return None;
    }
    let mut device = UNKNOWN_OBJECT;
    let mut size = 4u32;
    // SAFETY: the qualifier is one CFStringRef; `device` is 4 writable bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJECT,
            &addr(SEL_TRANSLATE_UID),
            std::mem::size_of::<*const c_void>() as u32,
            (&string as *const *const c_void).cast(),
            &mut size,
            (&mut device as *mut u32).cast(),
        )
    };
    // SAFETY: created above, released once.
    unsafe { CFRelease(string) };
    (status == 0 && device != UNKNOWN_OBJECT).then_some(device)
}

/// Whether any process has `device` running (`None`: unreadable).
pub fn is_running_somewhere(device: u32) -> Option<bool> {
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: `value` is 4 writable bytes and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(device, &addr(SEL_RUNNING_SOMEWHERE), 0, std::ptr::null(), &mut size, (&mut value as *mut u32).cast())
    };
    (status == 0).then_some(value != 0)
}

/// The device's nominal sample rate.
pub fn nominal_sample_rate(device: u32) -> Option<f64> {
    let mut value = 0f64;
    let mut size = 8u32;
    // SAFETY: `value` is 8 writable bytes and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(device, &addr(SEL_NOMINAL_RATE), 0, std::ptr::null(), &mut size, (&mut value as *mut f64).cast())
    };
    (status == 0).then_some(value)
}

/// HAL notifications on the HAL's own thread (process-wide, once).
fn notify_on_own_thread() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let null_loop: *const c_void = std::ptr::null();
        // SAFETY: the property takes a CFRunLoopRef by value; NULL is documented.
        unsafe {
            AudioObjectSetPropertyData(
                SYSTEM_OBJECT,
                &addr(SEL_RUN_LOOP),
                0,
                std::ptr::null(),
                std::mem::size_of::<*const c_void>() as u32,
                (&null_loop as *const *const c_void).cast(),
            );
        }
    });
}

extern "C" fn on_change(_object: u32, _count: u32, _addresses: *const PropertyAddress, client: *mut c_void) -> i32 {
    // SAFETY: `client` is the watcher's leaked `AtomicBool` ('static).
    let flag = unsafe { &*(client as *const AtomicBool) };
    flag.store(true, Ordering::Relaxed);
    0
}

/// Notices device-list changes and "running somewhere" changes of one
/// device; the owner re-reads ([`DeviceWatcher::take_changed`]).
pub struct DeviceWatcher {
    /// Leaked: a callback may still be in flight while a listener is
    /// removed, so the flag outlives every registration.
    flag: &'static AtomicBool,
    running_on: Option<u32>,
}

impl Default for DeviceWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceWatcher {
    pub fn new() -> Self {
        notify_on_own_thread();
        let flag: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
        let watcher = Self { flag, running_on: None };
        watcher.add(SYSTEM_OBJECT, SEL_DEVICES);
        watcher
    }

    fn client(&self) -> *mut c_void {
        (self.flag as *const AtomicBool).cast_mut().cast()
    }

    fn add(&self, object: u32, selector: u32) {
        // SAFETY: the client pointer is 'static.
        unsafe { AudioObjectAddPropertyListener(object, &addr(selector), on_change, self.client()) };
    }

    fn remove(&self, object: u32, selector: u32) {
        // A bad-object status is normal for a device that just went away.
        // SAFETY: the pointer that was registered.
        unsafe { AudioObjectRemovePropertyListener(object, &addr(selector), on_change, self.client()) };
    }

    /// Watches "running somewhere" on `device` (moving the listener when
    /// the device id changed; `None`: no device).
    pub fn watch_running(&mut self, device: Option<u32>) {
        if device == self.running_on {
            return;
        }
        if let Some(old) = self.running_on.take() {
            self.remove(old, SEL_RUNNING_SOMEWHERE);
        }
        if let Some(new) = device {
            self.add(new, SEL_RUNNING_SOMEWHERE);
        }
        self.running_on = device;
    }

    /// Whether something changed since the last call (true at first).
    pub fn take_changed(&self) -> bool {
        self.flag.swap(false, Ordering::Relaxed)
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.watch_running(None);
        self.remove(SYSTEM_OBJECT, SEL_DEVICES);
    }
}

/// Mono frames rendered per callback at most (larger device buffers get
/// the first part, then silence; the HAL never asks for this many at 256).
const SCRATCH_FRAMES: usize = 8_192;

/// Fills a mono buffer at 48 kHz, on the IO thread (no locks, no
/// allocation).
pub type MonoRender = Box<dyn FnMut(&mut [f32]) + Send>;

/// What the IOProc owns: the render callback and a preallocated scratch.
struct FeedContext {
    render: MonoRender,
    scratch: Vec<f32>,
}

/// IO thread: one mono render, copied to every channel of every buffer.
/// No allocation, no locks of its own.
extern "C" fn feed_io(
    _device: u32,
    _now: *const c_void,
    _input: *const AudioBufferList,
    _input_time: *const c_void,
    output: *mut AudioBufferList,
    _output_time: *const c_void,
    client: *mut c_void,
) -> i32 {
    if output.is_null() || client.is_null() {
        return 0;
    }
    // SAFETY: `client` is the `FeedContext` boxed in `FeedOutput`, alive
    // until after `AudioDeviceStop` returned; only this thread touches it.
    let context = unsafe { &mut *(client as *mut FeedContext) };
    // SAFETY: CoreAudio passes a valid list of `count` buffers.
    let count = unsafe { (*output).count } as usize;
    // SAFETY: the buffers follow the count (a C flexible array).
    let buffer = |i: usize| unsafe { &*std::ptr::addr_of!((*output).buffers).cast::<AudioBuffer>().add(i) };
    if count == 0 {
        return 0;
    }
    let first = buffer(0);
    let channels = (first.channels as usize).max(1);
    let frames = (first.byte_size as usize / (4 * channels)).min(SCRATCH_FRAMES);
    let mono = &mut context.scratch[..frames];
    (context.render)(mono);
    for i in 0..count {
        let target = buffer(i);
        if target.data.is_null() {
            continue;
        }
        let samples = target.byte_size as usize / 4;
        // SAFETY: `data` holds `byte_size` bytes of Float32 samples.
        let out = unsafe { std::slice::from_raw_parts_mut(target.data.cast::<f32>(), samples) };
        out.fill(0.0);
        spread_mono(mono, out, (target.channels as usize).max(1));
    }
    0
}

/// Plays a mono render callback into the device with `uid` through an
/// IOProc (the feed device is hidden: no cpal). Stops on drop.
pub struct FeedOutput {
    device: u32,
    proc_id: IoProcId,
    context: *mut FeedContext,
}

// SAFETY: the raw pointers are owned handles; the context is touched only
// by the IO thread until `drop` stopped the IO.
unsafe impl Send for FeedOutput {}

impl FeedOutput {
    /// Finds the device, asks for `buffer_frames` (best effort), checks
    /// the 48 kHz rate the render produces and starts the IO.
    pub fn start(uid: &str, buffer_frames: u32, render: MonoRender) -> Result<Self, String> {
        let device = device_id(uid).ok_or_else(|| format!("the device {uid} is missing (an older driver?)"))?;
        match nominal_sample_rate(device) {
            Some(rate) if rate == MIC_SAMPLE_RATE => {}
            other => return Err(format!("the mic feed runs at {other:?} Hz, not 48 kHz")),
        }
        // Best effort: the HAL clamps or refuses sizes outside the range.
        // SAFETY: a UInt32 property value.
        unsafe {
            AudioObjectSetPropertyData(
                device,
                &addr(SEL_BUFFER_FRAME_SIZE),
                0,
                std::ptr::null(),
                4,
                (&buffer_frames as *const u32).cast(),
            );
        }
        let context = Box::into_raw(Box::new(FeedContext { render, scratch: vec![0.0; SCRATCH_FRAMES] }));
        let mut proc_id: IoProcId = std::ptr::null_mut();
        // SAFETY: `context` stays alive until `drop` (or the failure paths)
        // after the IOProc is destroyed.
        let status = unsafe { AudioDeviceCreateIOProcID(device, feed_io, context.cast(), &mut proc_id) };
        if status != 0 || proc_id.is_null() {
            // SAFETY: never handed to a running IOProc.
            drop(unsafe { Box::from_raw(context) });
            return Err(format!("creating the mic feed IOProc failed (OSStatus {status})"));
        }
        // SAFETY: a created IOProc.
        let status = unsafe { AudioDeviceStart(device, proc_id) };
        if status != 0 {
            // SAFETY: destroyed once; the IO never started.
            unsafe { AudioDeviceDestroyIOProcID(device, proc_id) };
            drop(unsafe { Box::from_raw(context) });
            return Err(format!("starting the mic feed failed (OSStatus {status})"));
        }
        Ok(Self { device, proc_id, context })
    }
}

impl Drop for FeedOutput {
    fn drop(&mut self) {
        // SAFETY: `AudioDeviceStop` from a non-IO thread returns once the
        // IOProc will not run again; then the context can go.
        unsafe {
            AudioDeviceStop(self.device, self.proc_id);
            AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            drop(Box::from_raw(self.context));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only: the installed driver's mic devices resolve by UID (the
    /// feed although hidden), run at 48 kHz, and the mic's
    /// running-somewhere state is readable. Opens nothing.
    #[test]
    #[ignore = "needs the HAL driver with the mic devices installed"]
    fn the_driver_mic_devices_resolve_by_uid() {
        let mic = device_id(MIC_DEVICE_UID).expect("iPhone Mic");
        let feed = device_id(MIC_FEED_DEVICE_UID).expect("Mic Feed");
        assert_ne!(mic, feed);
        assert_eq!(nominal_sample_rate(feed), Some(MIC_SAMPLE_RATE));
        assert!(is_running_somewhere(mic).is_some());
        assert_eq!(device_id("dev.jash90.MacAudioBridge.NoSuchDevice"), None);
        let watcher = DeviceWatcher::new();
        assert!(watcher.take_changed(), "a fresh watcher reads once");
        assert!(!watcher.take_changed());
    }

    /// The whole device path: a constant played into the hidden feed comes
    /// out of "iPhone Mic" (captured with cpal, as a call app would), the
    /// mic counts as running while captured, and both stop cleanly. Needs
    /// microphone permission for the terminal running the test.
    #[cfg(feature = "cpal")]
    #[test]
    #[ignore = "needs the HAL driver with the mic devices installed and microphone permission"]
    fn a_constant_fed_into_the_feed_comes_out_of_iphone_mic() {
        use crate::{AudioSource, CpalSource, StreamCounters};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let mic = device_id(MIC_DEVICE_UID).expect("iPhone Mic");
        let mut watcher = DeviceWatcher::new();
        watcher.watch_running(Some(mic));
        let _ = watcher.take_changed();
        let feed = FeedOutput::start(MIC_FEED_DEVICE_UID, 256, Box::new(|out: &mut [f32]| out.fill(0.25))).expect("feed");
        let (producer, mut consumer) = bridge_core::spsc::spsc_ring(96_000);
        let mut capture = CpalSource::named("iPhone Mic (Mac Audio Bridge)".to_owned());
        capture.start(producer, Arc::new(StreamCounters::default())).expect("capture");
        let start = Instant::now();
        let mut latest = vec![0f32; 0];
        let mut buffer = vec![0f32; 4_096];
        while start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
            let read = consumer.read(&mut buffer);
            if read > 0 {
                latest = buffer[..read].to_vec();
            }
        }
        assert_eq!(is_running_somewhere(mic), Some(true), "captured, so running");
        assert!(watcher.take_changed(), "the running change was notified");
        let settled = &latest[latest.len().saturating_sub(256)..];
        assert!(!settled.is_empty(), "nothing captured (microphone permission?)");
        assert!(settled.iter().all(|v| (v - 0.25).abs() < 1e-3), "captured {:?}", &settled[..8.min(settled.len())]);
        capture.stop();
        drop(feed);
        let stopped = Instant::now();
        while is_running_somewhere(mic) == Some(true) {
            assert!(stopped.elapsed() < Duration::from_secs(3), "the mic still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(feature = "cpal")]
    #[test]
    #[ignore = "needs the HAL driver with the mic devices installed"]
    fn the_hidden_feed_is_not_in_the_cpal_output_list() {
        let outputs = crate::output_device_names().unwrap();
        assert!(!outputs.iter().any(|name| name == "Mac Audio Bridge Mic Feed"), "{outputs:?}");
    }
}
