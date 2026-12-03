//! What the audio system reports: processes that use audio, output devices and the default
//! output. Plain data, filled by a backend ([`crate::AudioSystem`]) and consumed by the mixer.

/// A Core Audio object id (process object, device). Zero means "unknown".
pub type ObjectId = u32;

/// One process the audio system knows (a Core Audio process object).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioProcess {
    /// The process object (what a tap is created for).
    pub object_id: ObjectId,
    /// Unix process id.
    pub pid: i32,
    /// Bundle identifier; `None` or empty for command-line tools.
    pub bundle_id: Option<String>,
    /// Path of the executable, used only for the display name and as the fallback key.
    pub executable: Option<String>,
    /// True while the process runs audio output.
    pub running_output: bool,
    /// The output devices the process currently plays to.
    pub output_devices: Vec<ObjectId>,
}

/// An output device a tap's audio can be played to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputDevice {
    /// Device object id.
    pub id: ObjectId,
    /// Persistent device UID (what an aggregate device names as its sub-device).
    pub uid: String,
    /// Human-readable name.
    pub name: String,
    /// Nominal sample rate in Hz.
    pub sample_rate: f64,
    /// Input streams of the device itself (a headset's microphone); `None` when they could not
    /// be read. See [`input_refusal`].
    pub input_streams: Option<u32>,
}

impl OutputDevice {
    /// Why per-app audio refuses this device as an output, if it does ([`input_refusal`]).
    pub fn refusal(&self) -> Option<String> {
        input_refusal(self.input_streams)
    }
}

/// Why an output device with `input_streams` input streams of its own is refused, if it is.
///
/// A device that is a headset (output and microphone as one device, possibly AirPods) gives
/// the aggregate device several input streams, and nothing in the headers says which one is
/// the tap: reading the wrong one would play the microphone to the output, and starting the
/// headset's input switches a Bluetooth headset to its call profile. Unknown counts as
/// refused, so a failed read never lets such a device through.
pub fn input_refusal(input_streams: Option<u32>) -> Option<String> {
    match input_streams {
        Some(0) => None,
        Some(n) => Some(format!(
            "the output device has a microphone of its own ({n} input stream{}); per-app audio does not support such outputs yet",
            if n == 1 { "" } else { "s" }
        )),
        None => Some("could not read whether the output device has a microphone of its own; per-app audio leaves it alone".into()),
    }
}

/// One reading of the audio system.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemSnapshot {
    /// Every process object, in any order.
    pub processes: Vec<AudioProcess>,
    /// The system's default output device.
    pub default_output: Option<ObjectId>,
    /// The default output and every device a process plays to (as far as they resolve).
    pub devices: Vec<OutputDevice>,
}

impl SystemSnapshot {
    /// The device with object id `id`, if it resolved.
    pub fn device(&self, id: ObjectId) -> Option<&OutputDevice> {
        self.devices.iter().find(|d| d.id == id)
    }
}

/// Prefix of the settings key for a process without a bundle identifier.
pub const EXECUTABLE_KEY_PREFIX: &str = "exe:";

/// The key per-app settings are stored under: the bundle identifier, or `exe:<file name>` for a
/// process without one. `None` when neither is known (such a process is not listed).
pub fn app_key(process: &AudioProcess) -> Option<String> {
    if let Some(bundle) = process.bundle_id.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        return Some(bundle.to_string());
    }
    let file = process.executable.as_deref().and_then(file_name)?;
    Some(format!("{EXECUTABLE_KEY_PREFIX}{file}"))
}

/// The name shown for a process: the outermost `*.app` bundle in its executable path (so a
/// helper inside `Example.app/Contents/Frameworks/...` shows as "Example"), else the
/// executable's file name, else the bundle identifier, else `pid <n>`.
pub fn display_name(process: &AudioProcess) -> String {
    if let Some(path) = process.executable.as_deref() {
        if let Some(app) = path.split('/').find_map(|part| part.strip_suffix(".app")).filter(|s| !s.is_empty()) {
            return app.to_string();
        }
        if let Some(file) = file_name(path) {
            return file.to_string();
        }
    }
    match process.bundle_id.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        Some(bundle) => bundle.to_string(),
        None => format!("pid {}", process.pid),
    }
}

fn file_name(path: &str) -> Option<&str> {
    path.rsplit('/').next().map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(bundle: Option<&str>, executable: Option<&str>) -> AudioProcess {
        AudioProcess {
            object_id: 7,
            pid: 4242,
            bundle_id: bundle.map(String::from),
            executable: executable.map(String::from),
            ..AudioProcess::default()
        }
    }

    #[test]
    fn the_key_is_the_bundle_id_or_the_executable() {
        assert_eq!(app_key(&process(Some("org.example.player"), Some("/bin/x"))).as_deref(), Some("org.example.player"));
        assert_eq!(app_key(&process(Some("  "), Some("/usr/bin/afplay"))).as_deref(), Some("exe:afplay"));
        assert_eq!(app_key(&process(None, Some("/usr/bin/afplay"))).as_deref(), Some("exe:afplay"));
        assert_eq!(app_key(&process(None, None)), None);
        assert_eq!(app_key(&process(None, Some("/"))), None);
    }

    #[test]
    fn the_name_is_the_outermost_app_bundle() {
        let helper = process(
            Some("org.example.browser.helper"),
            Some("/Applications/Example Browser.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper"),
        );
        assert_eq!(display_name(&helper), "Example Browser");
        assert_eq!(display_name(&process(None, Some("/usr/bin/afplay"))), "afplay");
        assert_eq!(display_name(&process(Some("org.example.daemon"), None)), "org.example.daemon");
        assert_eq!(display_name(&process(None, None)), "pid 4242");
    }

    #[test]
    fn a_device_is_found_by_id() {
        let snapshot = SystemSnapshot {
            devices: vec![OutputDevice { id: 3, uid: "speakers".into(), ..OutputDevice::default() }],
            ..SystemSnapshot::default()
        };
        assert_eq!(snapshot.device(3).map(|d| d.uid.as_str()), Some("speakers"));
        assert!(snapshot.device(4).is_none());
    }

    #[test]
    fn only_outputs_known_to_have_no_input_are_accepted() {
        assert_eq!(input_refusal(Some(0)), None);
        assert!(input_refusal(Some(1)).unwrap().contains("(1 input stream)"));
        assert!(input_refusal(Some(2)).unwrap().contains("(2 input streams)"));
        assert!(input_refusal(None).unwrap().contains("could not read"));
        let headset = OutputDevice { input_streams: Some(1), ..OutputDevice::default() };
        assert!(headset.refusal().is_some());
    }
}
