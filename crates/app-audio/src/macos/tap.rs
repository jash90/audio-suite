//! One app's tap: a `CATapDescription` stereo mixdown of the app's process objects, a private
//! aggregate device (the output device as main sub-device, plus the tap) and an IO callback on
//! it that renders tap input through [`AppRenderer`] to the device's output streams.
//!
//! Lifetime: created stopped; [`CoreAudioTap::start`] / [`CoreAudioTap::stop`] run the IO;
//! dropping it stops IO, destroys the IOProc, the aggregate device and the tap, in that order,
//! and frees the render context last. Taps and private aggregate devices belong to this process:
//! `kAudioAggregateDeviceIsPrivateKey` ("private to the process that created it ... not
//! persistent across launches"), so even a crash leaves nothing behind in the system.

use super::hal::{address, check, get_f64, get_ids, set_raw, status_text, GLOBAL, INPUT};
use crate::channel::TapChannel;
use crate::mixer::TapRequest;
use crate::render::{write_output_buffer, AppRenderer};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceIsStackedKey, kAudioAggregateDeviceMainSubDeviceKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceSubDeviceListKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreams, kAudioSubDeviceUIDKey,
    kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey, kAudioTapPropertyDescription,
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart, AudioDeviceStop,
    AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap, AudioHardwareDestroyAggregateDevice,
    AudioHardwareDestroyProcessTap, AudioObjectGetPropertyData, AudioObjectID, CATapDescription,
    CATapMuteBehavior,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use std::ffi::{c_void, CStr};
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// UID prefix of the aggregate devices made here (never offered as an output).
pub(crate) const AGGREGATE_UID_PREFIX: &str = "dev.audiosuite.app-audio.";

static INSTANCE: AtomicU32 = AtomicU32::new(0);

/// Sample rate used when neither the aggregate nor the output reports one.
const FALLBACK_SAMPLE_RATE: f64 = 48_000.0;

/// What the IO callback owns. Allocated before the IOProc is registered, freed after it is
/// destroyed.
struct RenderContext {
    renderer: AppRenderer,
}

/// A live tap of one app. See the module docs.
pub struct CoreAudioTap {
    description: Retained<CATapDescription>,
    tap_id: AudioObjectID,
    aggregate_id: AudioObjectID,
    io_proc: AudioDeviceIOProcID,
    context: *mut RenderContext,
    running: bool,
}

// SAFETY: the Core Audio calls made through this type take object ids and may be called from
// any thread; the tap description is a plain value object that is only touched by the owner
// (the mixer, behind its mutex); the render context is only touched by the IO callback until
// `Drop` has destroyed the IOProc.
unsafe impl Send for CoreAudioTap {}

fn ns_key(key: &CStr) -> Retained<NSString> {
    NSString::from_str(key.to_str().unwrap_or_default())
}

fn dictionary(entries: &[(&CStr, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<Retained<NSString>> = entries.iter().map(|(k, _)| ns_key(k)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|(_, v)| *v).collect();
    NSDictionary::from_slices(&key_refs, &values)
}

fn mute_behavior(mute: bool) -> CATapMuteBehavior {
    if mute {
        CATapMuteBehavior::Muted
    } else {
        CATapMuteBehavior::Unmuted
    }
}

impl CoreAudioTap {
    /// Creates the tap, the aggregate device and the (stopped) IOProc. On error everything
    /// made so far is destroyed again.
    pub(crate) fn create(request: &TapRequest, channel: Arc<TapChannel>) -> Result<Self, String> {
        let instance = INSTANCE.fetch_add(1, Ordering::Relaxed);

        // 1. The tap: a stereo mixdown of the app's process objects.
        let numbers: Vec<Retained<NSNumber>> = request.process_objects.iter().map(|id| NSNumber::new_u32(*id)).collect();
        let number_refs: Vec<&NSNumber> = numbers.iter().map(|n| &**n).collect();
        let processes = NSArray::from_slice(&number_refs);
        // SAFETY: plain Objective-C initialiser and setters on a fresh object.
        let description = unsafe {
            let description = CATapDescription::initStereoMixdownOfProcesses(CATapDescription::alloc(), &processes);
            description.setName(&NSString::from_str(&format!("Audio Suite: {}", request.name)));
            description.setUUID(&NSUUID::new());
            description.setPrivate(true);
            description.setMuteBehavior(mute_behavior(request.mute_original));
            description
        };
        let mut tap = CoreAudioTap {
            description,
            tap_id: 0,
            aggregate_id: 0,
            io_proc: None,
            context: std::ptr::null_mut(),
            running: false,
        };
        let mut tap_id: AudioObjectID = 0;
        // SAFETY: a valid description and a valid out pointer.
        let status = unsafe { AudioHardwareCreateProcessTap(Some(&tap.description), &mut tap_id) };
        check(status, "Creating the process tap")?;
        tap.tap_id = tap_id;

        // 2. The private aggregate device: output device (clock) + tap.
        // SAFETY: getter on a live object.
        let tap_uid = unsafe { tap.description.UUID().UUIDString() };
        let output_uid = NSString::from_str(&request.output.uid);
        let aggregate_uid = NSString::from_str(&format!("{AGGREGATE_UID_PREFIX}{}.{instance}", std::process::id()));
        let aggregate_name = NSString::from_str(&format!("Audio Suite app audio {instance}"));
        let yes = NSNumber::new_bool(true);
        let no = NSNumber::new_bool(false);
        let sub_device = dictionary(&[(kAudioSubDeviceUIDKey, &output_uid)]);
        let sub_tap = dictionary(&[(kAudioSubTapUIDKey, &tap_uid), (kAudioSubTapDriftCompensationKey, &yes)]);
        let sub_devices = NSArray::from_slice(&[&*sub_device]);
        let sub_taps = NSArray::from_slice(&[&*sub_tap]);
        let composition = dictionary(&[
            (kAudioAggregateDeviceNameKey, &aggregate_name),
            (kAudioAggregateDeviceUIDKey, &aggregate_uid),
            (kAudioAggregateDeviceIsPrivateKey, &yes),
            (kAudioAggregateDeviceIsStackedKey, &no),
            (kAudioAggregateDeviceTapAutoStartKey, &no),
            (kAudioAggregateDeviceMainSubDeviceKey, &output_uid),
            (kAudioAggregateDeviceSubDeviceListKey, &sub_devices),
            (kAudioAggregateDeviceTapListKey, &sub_taps),
        ]);
        // SAFETY: NSDictionary is toll-free bridged with CFDictionary; `composition` outlives
        // the call.
        let composition_cf: &CFDictionary = unsafe { &*(Retained::as_ptr(&composition) as *const CFDictionary) };
        let mut aggregate_id: AudioObjectID = 0;
        // SAFETY: a valid dictionary and out pointer.
        let status = unsafe { AudioHardwareCreateAggregateDevice(composition_cf, NonNull::from(&mut aggregate_id)) };
        check(status, "Creating the aggregate device")?;
        tap.aggregate_id = aggregate_id;
        tap.check_single_input_stream()?;

        // 3. The renderer at the aggregate's rate (the output device's, as its main sub-device).
        let sample_rate = get_f64(aggregate_id, address(kAudioDevicePropertyNominalSampleRate, GLOBAL))
            .ok()
            .filter(|r| *r > 0.0)
            .or(Some(request.output.sample_rate).filter(|r| *r > 0.0))
            .unwrap_or(FALLBACK_SAMPLE_RATE);
        let renderer = AppRenderer::new(sample_rate, channel).map_err(|e| format!("audio chain: {e}"))?;
        tap.context = Box::into_raw(Box::new(RenderContext { renderer }));

        // 4. The IOProc.
        let mut io_proc: AudioDeviceIOProcID = None;
        // SAFETY: `io_proc_callback` matches `AudioDeviceIOProc`; the context stays valid until
        // `Drop` has destroyed the IOProc.
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                aggregate_id,
                Some(io_proc_callback),
                tap.context.cast(),
                NonNull::from(&mut io_proc),
            )
        };
        check(status, "Registering the audio callback")?;
        tap.io_proc = io_proc;

        Ok(tap)
    }

    /// Refuses an output device that has input streams of its own (a headset): the aggregate
    /// then has several input streams, and nothing in the headers says which one is the tap.
    /// Reading the wrong one would play the microphone to the output, and starting the
    /// headset's input switches a Bluetooth headset to its call profile. Failing here leaves
    /// the app untouched (the mixer shows the error on its row). Live-test item.
    fn check_single_input_stream(&self) -> Result<(), String> {
        let streams = get_ids(self.aggregate_id, address(kAudioDevicePropertyStreams, INPUT)).map(|s| s.len()).unwrap_or(0);
        if streams > 1 {
            return Err(format!(
                "the output device has a microphone of its own ({} input streams); per-app audio does not support such outputs yet",
                streams - 1
            ));
        }
        Ok(())
    }
}

impl crate::mixer::TapControl for CoreAudioTap {
    fn start(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        // SAFETY: a registered IOProc on a live aggregate device.
        check(unsafe { AudioDeviceStart(self.aggregate_id, self.io_proc) }, "Starting the audio callback")?;
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) {
        if self.running {
            // SAFETY: as in `start`.
            unsafe { AudioDeviceStop(self.aggregate_id, self.io_proc) };
            self.running = false;
        }
    }

    /// Changes the live tap's mute behaviour through `kAudioTapPropertyDescription` ("can be
    /// used to modify and set the description of an existing tap").
    fn set_mute_original(&mut self, mute: bool) -> Result<(), String> {
        // SAFETY: setter on a live object; the property value is the description pointer.
        let status = unsafe {
            self.description.setMuteBehavior(mute_behavior(mute));
            let pointer: *const CATapDescription = Retained::as_ptr(&self.description);
            set_raw(
                self.tap_id,
                address(kAudioTapPropertyDescription, GLOBAL),
                std::mem::size_of::<*const CATapDescription>() as u32,
                (&pointer as *const *const CATapDescription).cast(),
            )
        };
        if status != 0 {
            return Err(format!("changing the tap's mute behaviour failed ({})", status_text(status)));
        }
        // Read the description back: a set that reported success but did not apply would
        // leave the original and the processed audio both playing.
        match self.applied_mute_behavior() {
            Some(applied) if applied == mute_behavior(mute) => Ok(()),
            Some(_) => Err("the tap did not take the new mute behaviour".into()),
            None => Err("could not read the tap's description back".into()),
        }
    }
}

impl CoreAudioTap {
    /// The mute behaviour the live tap reports (`kAudioTapPropertyDescription`).
    fn applied_mute_behavior(&self) -> Option<CATapMuteBehavior> {
        let mut pointer: *mut CATapDescription = std::ptr::null_mut();
        let mut size = std::mem::size_of::<*mut CATapDescription>() as u32;
        let addr = address(kAudioTapPropertyDescription, GLOBAL);
        // SAFETY: the property value is a `CATapDescription*`, written into a pointer-sized
        // local. The headers do not state who owns the returned reference, so it is retained
        // here and released when `description` drops: at worst one description leaks per
        // switch, never an over-release.
        unsafe {
            let status = AudioObjectGetPropertyData(
                self.tap_id,
                NonNull::from(&addr),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut pointer).cast(),
            );
            if status != 0 {
                return None;
            }
            let description = Retained::retain(pointer)?;
            Some(description.isMuted())
        }
    }
}

impl Drop for CoreAudioTap {
    fn drop(&mut self) {
        // SAFETY: each object is destroyed once, in dependency order; the IOProc is stopped and
        // destroyed before its context is freed (`AudioDeviceStop` called outside the IO thread
        // returns after the callback has finished).
        unsafe {
            if self.running {
                AudioDeviceStop(self.aggregate_id, self.io_proc);
            }
            if self.io_proc.is_some() {
                AudioDeviceDestroyIOProcID(self.aggregate_id, self.io_proc);
            }
            if self.aggregate_id != 0 {
                AudioHardwareDestroyAggregateDevice(self.aggregate_id);
            }
            if self.tap_id != 0 {
                AudioHardwareDestroyProcessTap(self.tap_id);
            }
            if !self.context.is_null() {
                drop(Box::from_raw(self.context));
            }
        }
    }
}

/// The buffers of an `AudioBufferList` (a C struct with a trailing variable-length array).
///
/// # Safety
/// `list` must be a valid buffer list for the duration of `'a`.
unsafe fn buffers<'a>(list: NonNull<AudioBufferList>) -> &'a [AudioBuffer] {
    let list = list.as_ptr();
    let count = (*list).mNumberBuffers as usize;
    std::slice::from_raw_parts(std::ptr::addr_of!((*list).mBuffers).cast::<AudioBuffer>(), count)
}

/// The IO callback (realtime thread): no allocation, no locks, no logging.
unsafe extern "C-unwind" fn io_proc_callback(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    if client.is_null() {
        return 0;
    }
    // SAFETY: `client` is the `RenderContext` registered with this IOProc; only this callback
    // touches it while the IOProc exists, and Core Audio does not run one IOProc concurrently.
    let context = &mut *client.cast::<RenderContext>();
    // A panic must not unwind into Core Audio.
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| render(context, input, output)));
    0
}

/// Tap input (the last input buffer that carries data) through the renderer to every output
/// buffer.
unsafe fn render(context: &mut RenderContext, input: NonNull<AudioBufferList>, output: NonNull<AudioBufferList>) {
    let tap = buffers(input).iter().rev().find(|b| !b.mData.is_null() && b.mNumberChannels > 0);
    let tap_input = tap.map(|b| {
        let samples = std::slice::from_raw_parts(b.mData.cast::<f32>().cast_const(), b.mDataByteSize as usize / 4);
        (samples, b.mNumberChannels as usize)
    });
    let outputs = buffers(output);
    let total_channels: usize = outputs.iter().map(|b| b.mNumberChannels as usize).sum();
    let frames = outputs
        .iter()
        .find(|b| !b.mData.is_null() && b.mNumberChannels > 0)
        .map(|b| b.mDataByteSize as usize / 4 / b.mNumberChannels as usize)
        .or_else(|| tap_input.map(|(samples, channels)| samples.len() / channels))
        .unwrap_or(0);
    context.renderer.render(tap_input, frames, |offset, block| {
        let mut first_channel = 0;
        for buffer in outputs {
            let channels = buffer.mNumberChannels as usize;
            if !buffer.mData.is_null() && channels > 0 {
                // SAFETY: Core Audio hands out `mDataByteSize` writable bytes of Float32 samples.
                let out = std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), buffer.mDataByteSize as usize / 4);
                write_output_buffer(block, offset, out, channels, first_channel, total_channels);
            }
            first_channel += channels;
        }
    });
}
