//! macOS media system: port of the Swift Mac sender's `NowPlayingMonitor`
//! and `MediaCommandSender`.
//!
//! Reading: since macOS 15.4 MediaRemote answers Now Playing queries only
//! for entitled processes, so (like the Swift sender) this runs
//! ungive/mediaremote-adapter (BSD-3-Clause): the entitled `/usr/bin/perl`
//! loads `MediaRemoteAdapter.framework` and streams JSON lines on stdout.
//! No permission is needed. The child is restarted with a backoff when it
//! exits. The adapter is built from the vendored sources in
//! `apple/mac-audio-bridge/ThirdParty/mediaremote-adapter` (Xcode scheme
//! `MediaRemoteAdapter`) and bundled into the release tray app by
//! `scripts/release-macos-tray.sh`. At run time it is found through
//! `AUDIO_SUITE_MEDIAREMOTE_ADAPTER`, next to the executable (or in its app
//! bundle), or in an installed Mac Audio Bridge app (the Swift
//! sender) ([`AdapterPaths::find`]).
//!
//! Commands: `MRMediaRemoteSendCommand` (private MediaRemote.framework,
//! resolved with dlopen / dlsym). Sending still works for unentitled
//! processes (only reading was locked down). If it reports failure, the
//! adapter's `send` function is used for that command instead (the Swift sender falls
//! back to media keys, which need the Accessibility permission).

use std::ffi::{c_void, CStr, CString};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_proto::media::{MediaCommand, MediaRemoteAdapterStream};

use crate::now_playing::{
    artwork_variants, ArtworkCache, ArtworkSource, ArtworkVariants, MediaSystem, NowPlayingEvent, NowPlayingSample,
};

const PERL: &str = "/usr/bin/perl";
const SCRIPT: &str = "mediaremote-adapter.pl";
const FRAMEWORK: &str = "MediaRemoteAdapter.framework";
/// Swift `NowPlayingMonitor.backoff`, seconds.
const BACKOFF: [u64; 5] = [1, 2, 5, 15, 60];
/// Overrides where the adapter is looked for.
pub const ADAPTER_ENV: &str = "AUDIO_SUITE_MEDIAREMOTE_ADAPTER";

/// Where the adapter script and framework are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterPaths {
    pub script: PathBuf,
    pub framework: PathBuf,
}

impl AdapterPaths {
    /// Layouts tried below a candidate directory: flat, an `.app` bundle,
    /// and an executable inside a bundle's `Contents/MacOS`.
    const LAYOUTS: [(&'static str, &'static str); 3] = [
        ("", ""),
        ("Contents/Resources", "Contents/Frameworks"),
        ("../Resources", "../Frameworks"),
    ];

    /// The adapter below `dir`, if complete.
    pub fn in_dir(dir: &Path) -> Option<Self> {
        Self::LAYOUTS.iter().find_map(|(resources, frameworks)| {
            let script = dir.join(resources).join(SCRIPT);
            let framework = dir.join(frameworks).join(FRAMEWORK);
            let binary = framework.join("MediaRemoteAdapter");
            (script.is_file() && binary.exists()).then_some(Self { script, framework })
        })
    }

    /// The first complete adapter in `candidates`.
    pub fn find_in(candidates: &[PathBuf]) -> Option<Self> {
        candidates.iter().find_map(|dir| Self::in_dir(dir))
    }

    /// Where the adapter is looked for, in order.
    pub fn candidates() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(dir) = std::env::var_os(ADAPTER_ENV) {
            out.push(PathBuf::from(dir));
        }
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            out.push(dir);
        }
        // The Swift sender app, if installed.
        let app = "Mac Audio Bridge.app";
        if let Some(home) = std::env::var_os("HOME") {
            out.push(Path::new(&home).join("Applications").join(app));
        }
        out.push(Path::new("/Applications").join(app));
        out
    }

    pub fn find() -> Option<Self> {
        Self::find_in(&Self::candidates())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(PERL);
        command.arg(&self.script).arg(&self.framework);
        command
    }
}

// MARK: - The system

struct Shared {
    stop: AtomicBool,
    child: Mutex<Option<Child>>,
}

pub struct MacMediaSystem {
    adapter: Option<AdapterPaths>,
    send_command: Option<SendCommand>,
    shared: Arc<Shared>,
    commands: Option<Sender<(MediaCommand, Option<bool>)>>,
    threads: Vec<JoinHandle<()>>,
}

impl MacMediaSystem {
    /// `Err` only when neither reading nor sending is possible.
    pub fn new() -> Result<Self, String> {
        let adapter = AdapterPaths::find();
        let send_command = media_remote_send_command();
        if adapter.is_none() && send_command.is_none() {
            return Err(format!(
                "media control unavailable: mediaremote-adapter not found (set {ADAPTER_ENV}) and MediaRemote is missing"
            ));
        }
        Ok(Self::with(adapter, send_command))
    }

    fn with(adapter: Option<AdapterPaths>, send_command: Option<SendCommand>) -> Self {
        Self {
            adapter,
            send_command,
            shared: Arc::new(Shared {
                stop: AtomicBool::new(false),
                child: Mutex::new(None),
            }),
            commands: None,
            threads: Vec::new(),
        }
    }

    /// The adapter in use (`None`: Now Playing cannot be read).
    pub fn adapter(&self) -> Option<&AdapterPaths> {
        self.adapter.as_ref()
    }
}

impl MediaSystem for MacMediaSystem {
    fn start(&mut self, events: Sender<NowPlayingEvent>) {
        if !self.threads.is_empty() {
            return;
        }
        match self.adapter.clone() {
            Some(paths) => {
                let shared = Arc::clone(&self.shared);
                if let Ok(thread) = std::thread::Builder::new()
                    .name("now-playing".into())
                    .spawn(move || monitor_loop(&paths, &events, &shared))
                {
                    self.threads.push(thread);
                }
            }
            None => {
                let _ = events.send(NowPlayingEvent::Unavailable(format!(
                    "Now Playing info is unavailable (mediaremote-adapter not found; set {ADAPTER_ENV})"
                )));
            }
        }
        let (tx, rx) = mpsc::channel::<(MediaCommand, Option<bool>)>();
        let (adapter, send_command, shared) = (self.adapter.clone(), self.send_command, Arc::clone(&self.shared));
        if let Ok(thread) = std::thread::Builder::new().name("media-commands".into()).spawn(move || {
            for (command, _is_playing) in rx {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                send(command, send_command, adapter.as_ref());
            }
        }) {
            self.commands = Some(tx);
            self.threads.push(thread);
        }
    }

    fn perform(&mut self, command: MediaCommand, is_playing: Option<bool>) {
        if let Some(commands) = &self.commands {
            let _ = commands.send((command, is_playing));
        }
    }

    fn can_control(&self) -> bool {
        self.send_command.is_some() || self.adapter.is_some()
    }

    fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(child) = lock(&self.shared.child).as_mut() {
            let _ = child.kill();
        }
        self.commands = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for MacMediaSystem {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Swift `MediaCommandSender.send`, with the adapter as the fallback.
/// MediaRemote is tried on every command; the adapter only serves the call
/// that MediaRemote refused (a failure is not remembered, so a later
/// command can succeed again).
fn send(command: MediaCommand, send_command: Option<SendCommand>, adapter: Option<&AdapterPaths>) {
    let id = media_remote_command(command);
    if let Some(send_command) = send_command {
        // SAFETY: the symbol has this C signature; a null options
        // dictionary is allowed.
        if unsafe { send_command(id, std::ptr::null()) } {
            return;
        }
    }
    if let Some(adapter) = adapter {
        let _ = adapter
            .command()
            .arg("send")
            .arg(id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// MRCommand values (kMRPlay = 0 … kMRPreviousTrack = 5).
pub fn media_remote_command(command: MediaCommand) -> u32 {
    match command {
        MediaCommand::Play => 0,
        MediaCommand::Pause => 1,
        MediaCommand::TogglePlayPause => 2,
        MediaCommand::NextTrack => 4,
        MediaCommand::PreviousTrack => 5,
    }
}

// MARK: - The adapter child (Swift NowPlayingMonitor)

/// The delay after `failures` earlier consecutive failures, seconds.
fn backoff_delay(failures: usize) -> u64 {
    BACKOFF[failures.min(BACKOFF.len() - 1)]
}

fn monitor_loop(paths: &AdapterPaths, events: &Sender<NowPlayingEvent>, shared: &Shared) {
    let mut failures = 0usize;
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let spawned = paths
            .command()
            .args(["stream", "--debounce=100"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = spawned {
            let stdout = child.stdout.take();
            *lock(&shared.child) = Some(child);
            // stop() may have run between the check above and the store.
            if shared.stop.load(Ordering::SeqCst) {
                if let Some(child) = lock(&shared.child).as_mut() {
                    let _ = child.kill();
                }
            }
            let mut reader = AdapterReader::default();
            if let Some(stdout) = stdout {
                let mut lines = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match lines.read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if let Some(sample) = reader.line(&line) {
                        // A healthy stream resets the backoff.
                        failures = 0;
                        if events.send(NowPlayingEvent::Sample(Box::new(sample))).is_err() {
                            shared.stop.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            if let Some(mut child) = lock(&shared.child).take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            // Whatever it reported is no longer known.
            let _ = events.send(NowPlayingEvent::Sample(Box::default()));
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        if started.elapsed() > Duration::from_secs(60) {
            failures = 0;
        }
        let delay = Duration::from_secs(backoff_delay(failures));
        failures += 1;
        if failures >= BACKOFF.len() {
            let _ = events.send(NowPlayingEvent::Unavailable("Now Playing info is unavailable (adapter keeps exiting)".into()));
        }
        let until = Instant::now() + delay;
        while Instant::now() < until && !shared.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The adapter's stdout, one line at a time: the merged state, the
/// thumbnail (recomputed on change) and the player's name (cached).
#[derive(Default)]
struct AdapterReader {
    stream: MediaRemoteAdapterStream,
    artwork: ArtworkCache,
    app_names: std::collections::HashMap<String, Option<String>>,
}

impl AdapterReader {
    /// The new sample (`None`: not an adapter data line).
    fn line(&mut self, line: &[u8]) -> Option<NowPlayingSample> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if line.is_empty() {
            return None;
        }
        let snapshot = self.stream.consume(line).ok()?;
        let artwork = self.artwork.get(snapshot.as_ref(), artwork_thumbnail);
        let (artwork, compact_artwork) = match artwork {
            Some(variants) => (Some(variants.large), variants.compact),
            None => (None, None),
        };
        let app = snapshot.as_ref().and_then(|s| s.bundle_identifier.as_deref()).and_then(|bundle| {
            self.app_names.entry(bundle.to_owned()).or_insert_with(|| app_name(bundle)).clone()
        });
        Some(NowPlayingSample { snapshot, artwork, compact_artwork, app })
    }
}

// MARK: - MediaRemote (dlopen)

type SendCommand = unsafe extern "C" fn(u32, *const c_void) -> bool;

extern "C" {
    fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
}

const RTLD_LAZY: i32 = 0x1;

/// `MRMediaRemoteSendCommand` (`None`: the framework or symbol is gone).
fn media_remote_send_command() -> Option<SendCommand> {
    let path = c"/System/Library/PrivateFrameworks/MediaRemote.framework/MediaRemote";
    // SAFETY: plain C calls with valid NUL-terminated strings; the symbol is
    // `Boolean MRMediaRemoteSendCommand(MRCommand, CFDictionaryRef)`.
    unsafe {
        let handle = dlopen(path.as_ptr(), RTLD_LAZY);
        if handle.is_null() {
            return None;
        }
        let symbol = dlsym(handle, c"MRMediaRemoteSendCommand".as_ptr());
        if symbol.is_null() {
            return None;
        }
        Some(std::mem::transmute::<*mut c_void, SendCommand>(symbol))
    }
}

// MARK: - Core Foundation, ImageIO, Launch Services

type CFTypeRef = *const c_void;
type CFIndex = isize;

/// Opaque: only the address of the framework's callback structs is used.
#[repr(C)]
struct CFDictionaryCallBacks {
    _opaque: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryCallBacks;
    fn CFRelease(value: CFTypeRef);
    fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
    fn CFDataCreateMutable(allocator: CFTypeRef, capacity: CFIndex) -> CFTypeRef;
    fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
    fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(value: CFTypeRef) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: CFTypeRef, number_type: CFIndex, value: *mut c_void) -> bool;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: CFIndex,
        key_callbacks: *const CFDictionaryCallBacks,
        value_callbacks: *const CFDictionaryCallBacks,
    ) -> CFTypeRef;
    fn CFNumberCreate(allocator: CFTypeRef, number_type: CFIndex, value: *const c_void) -> CFTypeRef;
    fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const std::ffi::c_char, encoding: u32) -> CFTypeRef;
    fn CFStringGetCString(string: CFTypeRef, buffer: *mut std::ffi::c_char, size: CFIndex, encoding: u32) -> bool;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: CFIndex) -> CFTypeRef;
    fn CFURLCopyLastPathComponent(url: CFTypeRef) -> CFTypeRef;
}

#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    static kCGImageSourceCreateThumbnailFromImageAlways: CFTypeRef;
    static kCGImageSourceCreateThumbnailWithTransform: CFTypeRef;
    static kCGImageSourceThumbnailMaxPixelSize: CFTypeRef;
    static kCGImageDestinationLossyCompressionQuality: CFTypeRef;
    static kCGImagePropertyPixelWidth: CFTypeRef;
    static kCGImagePropertyPixelHeight: CFTypeRef;
    static kCGImagePropertyOrientation: CFTypeRef;
    fn CGImageSourceCreateWithData(data: CFTypeRef, options: CFTypeRef) -> CFTypeRef;
    fn CGImageSourceGetCount(source: CFTypeRef) -> usize;
    fn CGImageSourceGetType(source: CFTypeRef) -> CFTypeRef;
    fn CGImageSourceCopyPropertiesAtIndex(source: CFTypeRef, index: usize, options: CFTypeRef) -> CFTypeRef;
    fn CGImageSourceCreateThumbnailAtIndex(source: CFTypeRef, index: usize, options: CFTypeRef) -> CFTypeRef;
    fn CGImageDestinationCreateWithData(data: CFTypeRef, kind: CFTypeRef, count: usize, options: CFTypeRef) -> CFTypeRef;
    fn CGImageDestinationAddImage(destination: CFTypeRef, image: CFTypeRef, properties: CFTypeRef);
    fn CGImageDestinationFinalize(destination: CFTypeRef) -> bool;
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn LSCopyApplicationURLsForBundleIdentifier(bundle: CFTypeRef, error: *mut CFTypeRef) -> CFTypeRef;
}

const UTF8: u32 = 0x0800_0100;
const NUMBER_SINT32: CFIndex = 3;
const NUMBER_SINT64: CFIndex = 4;
const NUMBER_FLOAT64: CFIndex = 13;

/// A +1 Core Foundation reference, released on drop.
struct Owned(CFTypeRef);

impl Owned {
    fn new(value: CFTypeRef) -> Option<Self> {
        // Lazily: a null `Self` would be released on drop.
        (!value.is_null()).then(|| Self(value))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a non-null object this wrapper owns one reference to.
        unsafe { CFRelease(self.0) }
    }
}

fn cf_string(text: &str) -> Option<Owned> {
    let text = CString::new(text).ok()?;
    // SAFETY: a valid C string.
    Owned::new(unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) })
}

fn cf_dictionary(pairs: &[(CFTypeRef, CFTypeRef)]) -> Option<Owned> {
    let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
    // SAFETY: equally long arrays of valid CF objects; CFType callbacks
    // retain them.
    Owned::new(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            pairs.len() as CFIndex,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    })
}

/// Swift `ArtworkThumbnail.variants`: JPEGs of the artwork by
/// [`artwork_variants`] (the 600 px / quality ladder of [`fit_artwork`]),
/// within [`NowPlayingInfo::LARGE_ARTWORK_BYTES`] and within
/// [`NowPlayingInfo::MAX_ARTWORK_BYTES`]. `None`: not an image, or nothing
/// fits.
///
/// [`fit_artwork`]: crate::now_playing::fit_artwork
/// [`NowPlayingInfo::LARGE_ARTWORK_BYTES`]: bridge_proto::media::NowPlayingInfo::LARGE_ARTWORK_BYTES
/// [`NowPlayingInfo::MAX_ARTWORK_BYTES`]: bridge_proto::media::NowPlayingInfo::MAX_ARTWORK_BYTES
pub fn artwork_thumbnail(image: &[u8]) -> Option<ArtworkVariants> {
    artwork_variants(&ImageIoSource::new(image)?)
}

/// An image decoded lazily by ImageIO, with what Swift
/// `ArtworkThumbnail.jpeg` reads from its properties.
struct ImageIoSource<'a> {
    data: &'a [u8],
    source: Owned,
    /// Pixels (0: unknown), before the EXIF orientation is applied.
    width: u32,
    height: u32,
    /// A JPEG with orientation 1 (or none): it may be sent as is.
    upright_jpeg: bool,
}

impl<'a> ImageIoSource<'a> {
    /// `None`: not an image (no CGImageSource, or no image in it).
    fn new(data: &'a [u8]) -> Option<Self> {
        // SAFETY: valid pointer and length; CFDataCreate copies the bytes.
        let cf_data = Owned::new(unsafe { CFDataCreate(std::ptr::null(), data.as_ptr(), data.len() as CFIndex) })?;
        // SAFETY: a valid CFData; no options.
        let source = Owned::new(unsafe { CGImageSourceCreateWithData(cf_data.0, std::ptr::null()) })?;
        // SAFETY: a valid CGImageSource.
        if unsafe { CGImageSourceGetCount(source.0) } == 0 {
            return None;
        }
        // SAFETY: a valid CGImageSource; the copied dictionary is owned (and
        // may be missing: Swift reads `?? [:]`).
        let properties = Owned::new(unsafe { CGImageSourceCopyPropertiesAtIndex(source.0, 0, std::ptr::null()) });
        // SAFETY: framework constants.
        let (width_key, height_key, orientation_key) =
            unsafe { (kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight, kCGImagePropertyOrientation) };
        let property = |key| properties.as_ref().and_then(|p| int_value(p, key));
        let side = |key| property(key).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let (width, height) = (side(width_key), side(height_key));
        let orientation = property(orientation_key).unwrap_or(1);
        // SAFETY: a valid CGImageSource; the type is borrowed (Get rule).
        let kind = unsafe { CGImageSourceGetType(source.0) };
        let is_jpeg = cf_string_value(kind).is_some_and(|t| t.eq_ignore_ascii_case("public.jpeg"));
        Some(Self { data, source, width, height, upright_jpeg: is_jpeg && orientation == 1 })
    }
}

impl ArtworkSource for ImageIoSource<'_> {
    type Thumbnail = Owned;

    fn longest_side(&self) -> u32 {
        self.width.max(self.height)
    }

    fn as_is(&self) -> Option<&[u8]> {
        self.upright_jpeg.then_some(self.data)
    }

    /// Swift `ArtworkThumbnail.thumbnail`: EXIF orientation applied, aspect
    /// ratio kept, longest side at most `pixels` (never upscaled).
    fn thumbnail(&self, pixels: u32) -> Option<Owned> {
        let pixels = i32::try_from(pixels).ok()?;
        // SAFETY: CF calls with valid arguments; every +1 result is wrapped
        // in `Owned`, the statics are framework constants.
        unsafe {
            let size = Owned::new(CFNumberCreate(std::ptr::null(), NUMBER_SINT32, (&pixels as *const i32).cast()))?;
            let options = cf_dictionary(&[
                (kCGImageSourceCreateThumbnailFromImageAlways, kCFBooleanTrue),
                (kCGImageSourceCreateThumbnailWithTransform, kCFBooleanTrue),
                (kCGImageSourceThumbnailMaxPixelSize, size.0),
            ])?;
            Owned::new(CGImageSourceCreateThumbnailAtIndex(self.source.0, 0, options.0))
        }
    }

    /// Swift `ArtworkThumbnail.encode`.
    fn encode(&self, image: &Owned, quality: f64) -> Option<Vec<u8>> {
        encode_image(image, "public.jpeg", quality)
    }
}

/// `image` (a CGImage) as the image file type `kind` (a UTI).
fn encode_image(image: &Owned, kind: &str, quality: f64) -> Option<Vec<u8>> {
    // SAFETY: CF calls with valid arguments; every +1 result is wrapped in
    // `Owned`, the statics are framework constants.
    unsafe {
        let output = Owned::new(CFDataCreateMutable(std::ptr::null(), 0))?;
        let kind = cf_string(kind)?;
        let destination = Owned::new(CGImageDestinationCreateWithData(output.0, kind.0, 1, std::ptr::null()))?;
        let quality = Owned::new(CFNumberCreate(std::ptr::null(), NUMBER_FLOAT64, (&quality as *const f64).cast()))?;
        let properties = cf_dictionary(&[(kCGImageDestinationLossyCompressionQuality, quality.0)])?;
        CGImageDestinationAddImage(destination.0, image.0, properties.0);
        if !CGImageDestinationFinalize(destination.0) {
            return None;
        }
        let length = CFDataGetLength(output.0).max(0) as usize;
        let bytes = CFDataGetBytePtr(output.0);
        if bytes.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(bytes, length).to_vec())
    }
}

/// Swift `properties[key] as? Int`: the value when it is a CFNumber that
/// converts to an integer exactly.
fn int_value(dictionary: &Owned, key: CFTypeRef) -> Option<i64> {
    // SAFETY: a valid CFDictionary; the value is borrowed (Get rule) and
    // read as a number only after its type is checked.
    unsafe {
        let value = CFDictionaryGetValue(dictionary.0, key);
        if value.is_null() || CFGetTypeID(value) != CFNumberGetTypeID() {
            return None;
        }
        let mut number = 0i64;
        CFNumberGetValue(value, NUMBER_SINT64, (&mut number as *mut i64).cast()).then_some(number)
    }
}

/// A borrowed CFString's text (`None`: null or not convertible).
fn cf_string_value(string: CFTypeRef) -> Option<String> {
    if string.is_null() {
        return None;
    }
    let mut buffer = vec![0 as std::ffi::c_char; 256];
    // SAFETY: a valid CFString (the caller's), a buffer of the given size.
    unsafe {
        if !CFStringGetCString(string, buffer.as_mut_ptr(), buffer.len() as CFIndex, UTF8) {
            return None;
        }
        Some(CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned())
    }
}

/// Swift `MacMediaControl.appName`: "Spotify" for `com.spotify.client`
/// (the application's file name without `.app`; `None`: not installed).
pub fn app_name(bundle_identifier: &str) -> Option<String> {
    let bundle = cf_string(bundle_identifier)?;
    // SAFETY: a valid CFString; the copied array and string are owned.
    unsafe {
        let urls = Owned::new(LSCopyApplicationURLsForBundleIdentifier(bundle.0, std::ptr::null_mut()))?;
        if CFArrayGetCount(urls.0) < 1 {
            return None;
        }
        let url = CFArrayGetValueAtIndex(urls.0, 0);
        let name = Owned::new(CFURLCopyLastPathComponent(url))?;
        let mut buffer = vec![0 as std::ffi::c_char; 1024];
        if !CFStringGetCString(name.0, buffer.as_mut_ptr(), buffer.len() as CFIndex, UTF8) {
            return None;
        }
        let name = CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned();
        let name = name.strip_suffix(".app").unwrap_or(&name).to_owned();
        (!name.is_empty()).then_some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::now_playing::{fit_artwork, ARTWORK_PIXELS};
    use bridge_proto::media::NowPlayingInfo;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("now-playing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_adapter(script_dir: &Path, framework_dir: &Path) {
        std::fs::create_dir_all(script_dir).unwrap();
        std::fs::write(script_dir.join(SCRIPT), "").unwrap();
        let framework = framework_dir.join(FRAMEWORK);
        std::fs::create_dir_all(&framework).unwrap();
        std::fs::write(framework.join("MediaRemoteAdapter"), "").unwrap();
    }

    #[test]
    fn finds_flat_and_bundle_layouts() {
        let flat = temp_dir("flat");
        make_adapter(&flat, &flat);
        assert_eq!(
            AdapterPaths::in_dir(&flat),
            Some(AdapterPaths { script: flat.join(SCRIPT), framework: flat.join(FRAMEWORK) })
        );
        let app = temp_dir("app").join("Some.app");
        make_adapter(&app.join("Contents/Resources"), &app.join("Contents/Frameworks"));
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        assert!(AdapterPaths::in_dir(&app).is_some());
        assert!(AdapterPaths::in_dir(&app.join("Contents/MacOS")).is_some());
        let empty = temp_dir("empty");
        assert_eq!(AdapterPaths::in_dir(&empty), None);
        assert_eq!(AdapterPaths::find_in(&[empty.clone(), flat.clone()]).unwrap().script, flat.join(SCRIPT));
        // A script without the framework binary is not an adapter.
        let half = temp_dir("half");
        std::fs::write(half.join(SCRIPT), "").unwrap();
        std::fs::create_dir_all(half.join(FRAMEWORK)).unwrap();
        assert_eq!(AdapterPaths::in_dir(&half), None);
        for dir in [flat, app.parent().unwrap().to_path_buf(), empty, half] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn backoff_starts_at_one_second() {
        let delays: Vec<u64> = (0..7).map(backoff_delay).collect();
        assert_eq!(delays, vec![1, 2, 5, 15, 60, 60, 60]);
    }

    #[test]
    fn command_ids_match_swift() {
        let ids: Vec<u32> = MediaCommand::ALL.iter().map(|c| media_remote_command(*c)).collect();
        assert_eq!(ids, vec![0, 1, 2, 4, 5]);
    }

    #[test]
    fn reader_merges_diffs_and_skips_garbage() {
        let mut reader = AdapterReader::default();
        assert_eq!(reader.line(b"not json\n"), None);
        assert_eq!(reader.line(b"\n"), None);
        let first = reader
            .line(br#"{"type":"data","diff":false,"payload":{"title":"Song","artist":"A","playing":true,"duration":100,"elapsedTime":5,"timestamp":"2026-01-01T00:00:00Z"}}"#)
            .unwrap();
        let snapshot = first.snapshot.unwrap();
        assert_eq!(snapshot.title.as_deref(), Some("Song"));
        assert!(snapshot.is_playing);
        assert_eq!(first.artwork, None);
        assert_eq!(first.app, None);
        let paused = reader.line(br#"{"type":"data","diff":true,"payload":{"playing":false}}"#).unwrap();
        let paused = paused.snapshot.unwrap();
        assert!(!paused.is_playing);
        assert_eq!(paused.artist.as_deref(), Some("A"));
        let gone = reader.line(br#"{"type":"data","diff":false,"payload":{}}"#).unwrap();
        assert_eq!(gone.snapshot, None);
    }

    /// An uncompressed 24-bit BMP of noise (it compresses badly, so the
    /// sizing loop has to work).
    fn noise_bmp(side: u32) -> Vec<u8> {
        let row = (side * 3).div_ceil(4) * 4;
        let pixels = row * side;
        let mut out = Vec::new();
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(54 + pixels).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(side as i32).to_le_bytes());
        out.extend_from_slice(&(side as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&pixels.to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        let mut state = 0x1234_5678u32;
        for _ in 0..pixels {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            out.push(state as u8);
        }
        out
    }

    #[test]
    fn thumbnail_is_a_jpeg_within_budget() {
        let variants = artwork_thumbnail(&noise_bmp(600)).expect("a thumbnail");
        assert_eq!(&variants.large[..3], &[0xFF, 0xD8, 0xFF]);
        assert!(variants.large.len() <= NowPlayingInfo::LARGE_ARTWORK_BYTES, "{} bytes", variants.large.len());
        let compact = variants.compact.expect("a compact thumbnail");
        assert_eq!(&compact[..3], &[0xFF, 0xD8, 0xFF]);
        assert!(compact.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES, "{} bytes", compact.len());
    }

    /// Swift `ArtworkTests.image` as an uncompressed 24-bit BMP: smooth
    /// gradients plus seeded pixel noise, so JPEG sizes behave like a photo.
    fn picture_bmp(width: u32, height: u32, noise: i64, seed: u64) -> Vec<u8> {
        let mut state = seed;
        let mut pixels = vec![[0u8; 3]; (width * height) as usize];
        let (w, h) = (i64::from(width), i64::from(height));
        for y in 0..h {
            for x in 0..w {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let jitter = (state >> 58) as i64 * noise / 64 - noise / 2;
                let clamp = |v: i64| v.clamp(0, 255) as u8;
                pixels[(y * w + x) as usize] = [
                    clamp(x * 255 / w + jitter),
                    clamp(y * 255 / h - jitter),
                    clamp(((x / 7 + y / 5) % 2) * 120 + 60 + jitter),
                ];
            }
        }
        let row = (width * 3).div_ceil(4) * 4;
        let size = row * height;
        let mut out = Vec::with_capacity(54 + size as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(54 + size).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&(height as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        // Bottom-up rows of BGR, each padded to 4 bytes.
        for y in (0..height).rev() {
            let start = out.len();
            for x in 0..width {
                let [r, g, b] = pixels[(y * width + x) as usize];
                out.extend_from_slice(&[b, g, r]);
            }
            out.resize(start + row as usize, 0);
        }
        out
    }

    /// Swift `ArtworkTests.encoded`: `image` (any format ImageIO reads)
    /// re-encoded at its own size as `kind`.
    fn encoded(image: &[u8], kind: &str, quality: f64) -> Vec<u8> {
        let source = ImageIoSource::new(image).expect("an image");
        let full = source.thumbnail(source.longest_side()).expect("a full-size image");
        encode_image(&full, kind, quality).expect("encoded")
    }

    /// Swift `ArtworkTests.size(of:)`: width, height, is a JPEG.
    fn size_of(data: &[u8]) -> (u32, u32, bool) {
        let source = ImageIoSource::new(data).expect("an image");
        (source.width, source.height, source.as_is().is_some())
    }

    /// Swift `ArtworkTests.thumbnailBytes`.
    fn thumbnail_bytes(data: &[u8], pixels: u32, quality: f64) -> usize {
        let source = ImageIoSource::new(data).expect("an image");
        source.encode(&source.thumbnail(pixels).expect("a thumbnail"), quality).expect("a JPEG").len()
    }

    /// Swift `ArtworkTests.wide`: a 16:9 JPEG (YouTube-style artwork).
    fn wide() -> Vec<u8> {
        encoded(&picture_bmp(1280, 720, 60, 1), "public.jpeg", 0.9)
    }

    #[test]
    fn wide_source_keeps_its_aspect_at_600_px() {
        let variants = artwork_thumbnail(&wide()).expect("a thumbnail");
        assert_eq!(size_of(&variants.large), (ARTWORK_PIXELS, 338, true));
        assert!(variants.large.len() <= NowPlayingInfo::LARGE_ARTWORK_BYTES, "{} bytes", variants.large.len());
        let compact = variants.compact.expect("a compact thumbnail");
        assert!(compact.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES, "{} bytes", compact.len());
        let (width, height, is_jpeg) = size_of(&compact);
        assert!(is_jpeg);
        assert!(width >= 337, "{width}x{height}");
        // 16:9 within a pixel of rounding.
        assert!((i64::from(width) * 9 - i64::from(height) * 16).abs() <= 16, "{width}x{height}");
    }

    #[test]
    fn quality_drops_before_pixels() {
        let wide = wide();
        let at_035 = thumbnail_bytes(&wide, 600, 0.35);
        assert!(at_035 < thumbnail_bytes(&wide, 600, 0.7));
        let source = ImageIoSource::new(&wide).unwrap();
        let output = fit_artwork(&source, at_035).expect("fits at q 0.35");
        assert_eq!(output.len(), at_035);
        assert_eq!(size_of(&output).0, 600);
    }

    #[test]
    fn pixels_shrink_by_a_quarter_once_no_quality_fits() {
        let wide = wide();
        let at_035 = thumbnail_bytes(&wide, 600, 0.35);
        let source = ImageIoSource::new(&wide).unwrap();
        let output = fit_artwork(&source, at_035 - 1).expect("fits at 450 px");
        assert!(output.len() < at_035);
        assert_eq!(size_of(&output).0, 450);
    }

    #[test]
    fn small_jpeg_is_sent_as_is() {
        // What a Chromium browser hands MediaRemote for a video: about 150 px.
        let small = encoded(&picture_bmp(150, 83, 60, 1), "public.jpeg", 0.9);
        let source = ImageIoSource::new(&small).unwrap();
        assert_eq!(fit_artwork(&source, NowPlayingInfo::MAX_ARTWORK_BYTES).as_deref(), Some(small.as_slice()));
        let variants = artwork_thumbnail(&small).expect("a thumbnail");
        assert_eq!(variants.large, small);
        assert_eq!(variants.compact.as_deref(), Some(small.as_slice()));
    }

    #[test]
    fn small_png_is_re_encoded_as_jpeg_at_its_own_size() {
        let png = encoded(&picture_bmp(300, 300, 60, 1), "public.png", 0.9);
        assert_eq!(size_of(&png), (300, 300, false));
        let source = ImageIoSource::new(&png).unwrap();
        let output = fit_artwork(&source, NowPlayingInfo::LARGE_ARTWORK_BYTES).expect("a JPEG");
        assert_eq!(size_of(&output), (300, 300, true));
    }

    #[test]
    fn large_square_source_is_capped_at_600_px() {
        let square = encoded(&picture_bmp(1200, 1200, 120, 1), "public.jpeg", 0.9);
        let variants = artwork_thumbnail(&square).expect("a thumbnail");
        assert!(variants.large.len() <= NowPlayingInfo::LARGE_ARTWORK_BYTES);
        let (width, height, _) = size_of(&variants.large);
        assert!(width <= 600 && width == height, "{width}x{height}");
        let compact = variants.compact.expect("a compact thumbnail");
        assert!(compact.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES);
        if variants.large.len() > NowPlayingInfo::MAX_ARTWORK_BYTES {
            assert_ne!(compact, variants.large);
        }
    }

    #[test]
    fn a_budget_nothing_meets_has_no_artwork() {
        let wide = wide();
        assert_eq!(fit_artwork(&ImageIoSource::new(&wide).unwrap(), 200), None);
    }

    #[test]
    fn undecodable_artwork_has_no_thumbnail() {
        assert_eq!(artwork_thumbnail(b"not an image"), None);
        assert_eq!(artwork_thumbnail(&[]), None);
    }

    /// Reads the real Now Playing state through the installed adapter
    /// (read-only: sends no command). Run by hand:
    /// `cargo test -p bridge-engine --lib live_adapter -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the system's Now Playing state"]
    fn live_adapter_reports_now_playing() {
        let mut system = MacMediaSystem::new().expect("adapter or MediaRemote");
        assert!(system.adapter().is_some(), "mediaremote-adapter not found");
        let (tx, rx) = mpsc::channel();
        system.start(tx);
        // The adapter's first line can be an empty state; wait for a title.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut event = rx.recv_timeout(Duration::from_secs(10)).expect("an observation");
        while matches!(&event, NowPlayingEvent::Sample(s) if s.snapshot.is_none()) {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(next) => event = next,
                Err(_) => break,
            }
        }
        match event {
            NowPlayingEvent::Sample(sample) => {
                let info = crate::now_playing::make_info(&sample, system.can_control(), crate::stats::unix_timestamp());
                println!(
                    "playing: {:?}, app: {:?}, artwork: {:?} bytes, can control: {}, MediaRemote send: {}",
                    info.as_ref().map(|i| i.is_playing),
                    sample.app,
                    sample.artwork.as_ref().map(Vec::len),
                    system.can_control(),
                    system.send_command.is_some()
                );
                if let Some(artwork) = &sample.artwork {
                    assert!(artwork.len() <= NowPlayingInfo::LARGE_ARTWORK_BYTES);
                }
                if let Some(artwork) = &sample.compact_artwork {
                    assert!(artwork.len() <= NowPlayingInfo::MAX_ARTWORK_BYTES);
                }
            }
            NowPlayingEvent::Unavailable(reason) => panic!("unavailable: {reason}"),
        }
        system.stop();
    }

    #[test]
    fn can_control_follows_the_methods() {
        let system = MacMediaSystem::with(None, None);
        assert!(!system.can_control());
        let paths = AdapterPaths { script: "/nonexistent/a.pl".into(), framework: "/nonexistent/F.framework".into() };
        assert!(MacMediaSystem::with(Some(paths), None).can_control());
        unsafe extern "C" fn refuse(_: u32, _: *const c_void) -> bool {
            false
        }
        // A refused command does not disable MediaRemote for later ones.
        let system = MacMediaSystem::with(None, Some(refuse as SendCommand));
        send(MediaCommand::Play, system.send_command, None);
        assert!(system.can_control());
    }
}
