//! Settings that survive a restart, as JSON in the app's config directory
//! (`<config dir>/audio-suite/desktop.json`, next to the CLI's identity
//! files, so the app and `suite` share one source id and receiver id).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use bridge_engine::output_restore::OutputDeviceInfo;
use bridge_proto::quality::{InternetQuality, StreamQuality};
use bridge_proto::trust::NetworkAddress;
use bridge_proto::selection::ReceiverService;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{latency_name, parse_latency};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Capture device (`None`: the default input).
    pub sender_device: Option<String>,
    /// The user picked "Default input" on purpose, so the bridge loopback
    /// is not chosen for them while `sender_device` is empty.
    pub sender_default_input: bool,
    /// [`StreamQuality`] raw value, a LAN choice.
    pub quality: String,
    pub sender_volume: f32,
    /// Receiver service to stream to (`None`: automatic / the phone picks).
    pub receiver: Option<String>,
    /// The Mac played here last.
    pub source_mac: Option<String>,
    pub receiver_volume: f32,
    /// `low`, `balanced` or `safe`.
    pub latency: String,
    /// Off by default; the app changes the login item only when toggled.
    pub launch_at_login: bool,
    /// The "Manual address": a phone's receiver by IP address and UDP port
    /// (`ip:port`, IPv6 in brackets), as [`parse_manual_address`] writes it.
    pub manual_address: Option<String>,
    /// Stream to [`Self::manual_address`] instead of a Bonjour receiver.
    pub use_manual_address: bool,
    /// Now Playing to the phone and its play / pause / next / previous to
    /// this computer's player (`suite send` without `--no-media-control`).
    pub media_control: bool,
    /// Write the sender's 1 Hz stats and its events to JSONL files in the
    /// log folder (`suite send --log-dir`). Off by default; read at the
    /// next start of the sender.
    pub stats_log: bool,
    /// "Detailed logs": this suite's info and debug records go to the log
    /// file too (`diagnostics`), not only warnings and errors. Off by
    /// default; takes effect at once.
    pub diagnostic_logs: bool,
    /// Disconnect idle Bluetooth headphones (`bt-idle`) while the app runs.
    /// Off by default; resumed at launch when it was left on.
    pub bt_idle_enabled: bool,
    /// Minutes of output silence before they are disconnected.
    pub bt_idle_minutes: f64,
    /// macOS with the audio driver: stream while the Mac's default output
    /// is "iPhone (Mac Audio Bridge)" (the Swift sender's behaviour), with
    /// the sender running from launch. On by default, like the Swift app.
    pub follow_output: bool,
    /// The output "Switch back" restores (Swift UserDefaults
    /// `rememberedOutputUID` / `rememberedOutputName`).
    pub remembered_output_uid: Option<String>,
    pub remembered_output_name: Option<String>,
    /// [`InternetQuality`] raw value: the Opus rung on the Internet
    /// profile (the phone can change it while streaming).
    pub internet_quality: String,
    /// The tailnet address book (receiver service → its phone's tailnet
    /// addresses), learnt from phones' hellos; seeds the next start
    /// (Swift `tailnetBook` in UserDefaults).
    pub tailnet_book: BTreeMap<String, Vec<String>>,
}

/// Idle timeout choices, in minutes ([`Settings::sanitized`] clamps to them).
pub const BT_IDLE_MINUTES_RANGE: std::ops::RangeInclusive<f64> = 1.0..=240.0;
pub const BT_IDLE_DEFAULT_MINUTES: f64 = 10.0;

impl Default for Settings {
    fn default() -> Self {
        Self {
            sender_device: None,
            sender_default_input: false,
            quality: StreamQuality::default().raw_value().to_owned(),
            sender_volume: 1.0,
            receiver: None,
            source_mac: None,
            receiver_volume: 1.0,
            latency: latency_name(bridge_core::JitterLatencyMode::Balanced).to_owned(),
            launch_at_login: false,
            manual_address: None,
            use_manual_address: false,
            media_control: true,
            stats_log: false,
            diagnostic_logs: false,
            bt_idle_enabled: false,
            bt_idle_minutes: BT_IDLE_DEFAULT_MINUTES,
            follow_output: true,
            remembered_output_uid: None,
            remembered_output_name: None,
            internet_quality: InternetQuality::default().raw_value().to_owned(),
            tailnet_book: BTreeMap::new(),
        }
    }
}

/// Parses a typed "Manual address": an IP address (a phone's Tailscale
/// `100.x.y.z` or `fd7a:…`, or its LAN address) with an optional UDP port
/// (`ip:port`, IPv6 as `[ip]:port`); without one, the receiver's preferred
/// port. Host names are refused: the sender does not resolve names.
pub fn parse_manual_address(text: &str) -> Result<SocketAddr, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Type the phone's IP address.".into());
    }
    let address = if let Ok(address) = text.parse::<SocketAddr>() {
        address
    } else if let Ok(ip) = text.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        SocketAddr::new(ip, ReceiverService::PREFERRED_PORT)
    } else if let Some((_, port)) = text.rsplit_once(':').filter(|(host, _)| !host.contains(':') || host.ends_with(']')) {
        return Err(match port.parse::<u16>() {
            Ok(_) => format!("\"{text}\" is not an IP address; names are not resolved, use the phone's IP address."),
            Err(_) => format!("\"{port}\" is not a port (1 to 65535)."),
        });
    } else {
        return Err(format!("\"{text}\" is not an IP address; names are not resolved, use the phone's IP address."));
    };
    let ip = address.ip();
    if address.port() == 0 {
        return Err("The port must be from 1 to 65535.".into());
    }
    if ip.is_unspecified() || ip.is_multicast() || ip == IpAddr::from([255, 255, 255, 255]) {
        return Err(format!("{ip} is not a phone's address."));
    }
    Ok(address)
}

impl Settings {
    /// Replaces values a hand-edited or older file got wrong.
    pub fn sanitized(mut self) -> Self {
        let defaults = Settings::default();
        if self.quality().is_none() {
            self.quality = defaults.quality.clone();
        }
        if InternetQuality::from_raw_value(&self.internet_quality).is_none() {
            self.internet_quality = defaults.internet_quality.clone();
        }
        self.tailnet_book.retain(|service, addresses| {
            addresses.retain(|a| NetworkAddress::is_tailnet(a));
            !service.trim().is_empty() && !addresses.is_empty()
        });
        if parse_latency(&self.latency).is_none() {
            self.latency = defaults.latency.clone();
        }
        for volume in [&mut self.sender_volume, &mut self.receiver_volume] {
            *volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        }
        for name in [
            &mut self.sender_device,
            &mut self.receiver,
            &mut self.source_mac,
            &mut self.remembered_output_uid,
            &mut self.remembered_output_name,
        ] {
            if name.as_deref().is_some_and(|n| n.trim().is_empty()) {
                *name = None;
            }
        }
        self.manual_address =
            self.manual_address.as_deref().and_then(|text| parse_manual_address(text).ok()).map(|a| a.to_string());
        self.use_manual_address &= self.manual_address.is_some();
        self.bt_idle_minutes = if self.bt_idle_minutes.is_finite() {
            self.bt_idle_minutes.clamp(*BT_IDLE_MINUTES_RANGE.start(), *BT_IDLE_MINUTES_RANGE.end())
        } else {
            BT_IDLE_DEFAULT_MINUTES
        };
        self
    }

    /// The remembered output as the restore model takes it (built-in-ness
    /// is not stored, as in Swift; the name falls back to the UID).
    pub fn remembered_output(&self) -> Option<OutputDeviceInfo> {
        let uid = self.remembered_output_uid.clone()?;
        let name = self.remembered_output_name.clone().unwrap_or_else(|| uid.clone());
        Some(OutputDeviceInfo::new(uid, name, false))
    }

    /// Stores the remembered output; true when it changed.
    pub fn set_remembered_output(&mut self, device: Option<&OutputDeviceInfo>) -> bool {
        let uid = device.map(|d| d.uid.clone());
        let name = device.map(|d| d.name.clone());
        let changed = (self.remembered_output_uid != uid) || (self.remembered_output_name != name);
        self.remembered_output_uid = uid;
        self.remembered_output_name = name;
        changed
    }

    /// The manual address while it is in use.
    pub fn manual_target(&self) -> Option<SocketAddr> {
        if !self.use_manual_address {
            return None;
        }
        self.manual_address.as_deref().and_then(|text| parse_manual_address(text).ok())
    }

    /// Reads a settings file leniently: a field of the wrong type falls back
    /// to its default without taking the other fields with it; unknown
    /// fields are ignored; anything but a JSON object gives the defaults.
    pub fn from_json(text: &str) -> Settings {
        let Ok(Value::Object(file)) = serde_json::from_str::<Value>(text) else { return Settings::default() };
        let Ok(Value::Object(mut merged)) = serde_json::to_value(Settings::default()) else { return Settings::default() };
        for (key, value) in file {
            if !merged.contains_key(&key) {
                continue;
            }
            let mut candidate: Map<String, Value> = merged.clone();
            candidate.insert(key, value);
            if serde_json::from_value::<Settings>(Value::Object(candidate.clone())).is_ok() {
                merged = candidate;
            }
        }
        serde_json::from_value(Value::Object(merged)).unwrap_or_default()
    }

    pub fn internet_quality(&self) -> InternetQuality {
        InternetQuality::from_raw_value(&self.internet_quality).unwrap_or_default()
    }

    pub fn quality(&self) -> Option<StreamQuality> {
        StreamQuality::from_raw_value(&self.quality).filter(|q| StreamQuality::LAN_CHOICES.contains(q))
    }
}

pub trait SettingsStore: Send {
    fn load(&self) -> Settings;
    fn save(&self, settings: &Settings) -> io::Result<()>;
}

/// JSON file; a missing or unreadable file gives the defaults.
pub struct FileSettingsStore {
    path: PathBuf,
}

impl FileSettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `<config dir>/audio-suite/desktop.json` (`None`: no config dir).
    pub fn default_path() -> Option<PathBuf> {
        crate::identity::config_dir().map(|dir| dir.join("desktop.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SettingsStore for FileSettingsStore {
    fn load(&self) -> Settings {
        fs::read_to_string(&self.path).map(|text| Settings::from_json(&text)).unwrap_or_default().sanitized()
    }

    fn save(&self, settings: &Settings) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(settings).map_err(io::Error::other)?;
        // Write then rename, so a crash never leaves half a file.
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, text)?;
        fs::rename(&temporary, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("suite-desktop-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_saved_file_loads_back() {
        let dir = temp_dir("roundtrip");
        let store = FileSettingsStore::new(dir.join("nested").join("desktop.json"));
        assert_eq!(store.load(), Settings::default(), "missing file: defaults");
        let settings = Settings {
            sender_device: Some("Studio Interface".into()),
            sender_default_input: false,
            quality: "pcm".into(),
            sender_volume: 0.5,
            receiver: Some("Phone ABCD".into()),
            source_mac: Some("Desk".into()),
            receiver_volume: 0.25,
            latency: "low".into(),
            launch_at_login: true,
            manual_address: Some("100.64.0.10:49000".into()),
            use_manual_address: true,
            media_control: false,
            stats_log: true,
            diagnostic_logs: true,
            bt_idle_enabled: true,
            bt_idle_minutes: 25.0,
            follow_output: false,
            remembered_output_uid: Some("AA-BB-CC:output".into()),
            remembered_output_name: Some("AirPods".into()),
            internet_quality: "saver".into(),
            tailnet_book: BTreeMap::from([("Phone ABCD".to_owned(), vec!["100.64.0.20".to_owned()])]),
        };
        store.save(&settings).unwrap();
        assert_eq!(store.load(), settings);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bt_idle_timeout_is_clamped_and_defaults_off() {
        let defaults = Settings::default();
        assert!(!defaults.bt_idle_enabled);
        assert_eq!(defaults.bt_idle_minutes, BT_IDLE_DEFAULT_MINUTES);
        let clamp = |minutes: f64| Settings { bt_idle_minutes: minutes, ..Settings::default() }.sanitized().bt_idle_minutes;
        assert_eq!(clamp(0.0), 1.0);
        assert_eq!(clamp(10_000.0), 240.0);
        assert_eq!(clamp(f64::NAN), BT_IDLE_DEFAULT_MINUTES);
        assert_eq!(clamp(30.0), 30.0);
        // An older file without the fields keeps the rest and gets the defaults.
        let old = Settings::from_json(r#"{"quality":"pcm"}"#);
        assert!(!old.bt_idle_enabled && old.bt_idle_minutes == BT_IDLE_DEFAULT_MINUTES);
    }

    #[test]
    fn a_broken_or_partial_file_gives_sane_values() {
        let dir = temp_dir("broken");
        fs::create_dir_all(&dir).unwrap();
        let store = FileSettingsStore::new(dir.join("desktop.json"));
        fs::write(store.path(), "{ not json").unwrap();
        assert_eq!(store.load(), Settings::default());
        fs::write(store.path(), r#"{"quality":"mp3","senderVolume":7,"latency":"fast","receiver":"  "}"#).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.quality, Settings::default().quality);
        assert_eq!(loaded.sender_volume, 1.0);
        assert_eq!(loaded.latency, "balanced");
        assert_eq!(loaded.receiver, None);
        assert!(!loaded.launch_at_login, "off unless the user turned it on");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn internet_quality_and_the_address_book_are_sanitized() {
        let loaded = Settings::from_json(
            r#"{"internetQuality":"ultra","tailnetBook":{"Phone A":["100.64.0.20","192.0.2.7"],"Phone B":["192.0.2.8"]," ":["100.64.0.9"]}}"#,
        )
        .sanitized();
        assert_eq!(loaded.internet_quality, "standard");
        assert_eq!(loaded.internet_quality(), InternetQuality::Standard);
        assert_eq!(loaded.tailnet_book, BTreeMap::from([("Phone A".to_owned(), vec!["100.64.0.20".to_owned()])]));
        let old = Settings::from_json(r#"{"quality":"pcm"}"#);
        assert!(old.tailnet_book.is_empty());
        assert_eq!(old.internet_quality(), InternetQuality::default());
    }

    #[test]
    fn launch_at_login_is_off_by_default() {
        assert!(!Settings::default().launch_at_login);
    }

    #[test]
    fn internet_and_media_settings_have_safe_defaults() {
        let defaults = Settings::default();
        assert_eq!(defaults.manual_address, None);
        assert!(!defaults.use_manual_address, "no manual address unless the user chose one");
        assert!(defaults.media_control, "on, like suite send");
        // A file from before these settings: the defaults.
        let old = Settings::from_json(r#"{"quality":"pcm","launchAtLogin":true}"#).sanitized();
        assert_eq!(old.quality, "pcm");
        assert!(old.launch_at_login);
        assert_eq!((old.manual_address, old.use_manual_address, old.media_control), (None, false, true));
    }

    #[test]
    fn the_output_follow_setting_and_the_remembered_output_round_trip() {
        let defaults = Settings::default();
        assert!(defaults.follow_output, "on by default, like the Swift sender");
        assert_eq!(defaults.remembered_output(), None);
        // A file from before the setting: on.
        assert!(Settings::from_json(r#"{"quality":"pcm"}"#).sanitized().follow_output);
        let mut settings = Settings::default();
        let airpods = OutputDeviceInfo::new("AA-BB-CC:output", "AirPods", false);
        assert!(settings.set_remembered_output(Some(&airpods)));
        assert!(!settings.set_remembered_output(Some(&airpods)), "unchanged");
        settings.follow_output = false;
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains(r#""followOutput":false"#) && text.contains(r#""rememberedOutputUid":"AA-BB-CC:output""#));
        let loaded = Settings::from_json(&text).sanitized();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.remembered_output(), Some(airpods));
        // A name lost by hand: the UID stands for it (Swift).
        let loaded = Settings::from_json(r#"{"rememberedOutputUid":"Display:1","rememberedOutputName":"  "}"#).sanitized();
        assert_eq!(loaded.remembered_output(), Some(OutputDeviceInfo::new("Display:1", "Display:1", false)));
    }

    #[test]
    fn a_wrong_value_falls_back_alone() {
        let loaded = Settings::from_json(
            r#"{"quality":"opus96","mediaControl":"yes","manualAddress":42,"useManualAddress":true,"senderVolume":"loud","latency":"low"}"#,
        )
        .sanitized();
        assert_eq!(loaded.quality, "opus96", "the good fields survive");
        assert_eq!(loaded.latency, "low");
        assert!(loaded.media_control, "a string is not a bool: default");
        assert_eq!(loaded.sender_volume, 1.0);
        assert_eq!(loaded.manual_address, None);
        assert!(!loaded.use_manual_address, "nothing to use without an address");
        for text in ["", "[]", "null", "\"x\"", "{ broken"] {
            assert_eq!(Settings::from_json(text), Settings::default(), "{text}");
        }
    }

    #[test]
    fn a_hand_edited_manual_address_is_checked() {
        let load = |address: &str, used: bool| {
            Settings::from_json(&format!(r#"{{"manualAddress":{address:?},"useManualAddress":{used}}}"#)).sanitized()
        };
        let good = load(" 100.64.0.10 ", true);
        assert_eq!(good.manual_address.as_deref(), Some("100.64.0.10:49000"), "normalized, preferred port");
        assert_eq!(good.manual_target(), Some("100.64.0.10:49000".parse().unwrap()));
        let off = load("100.64.0.10:50000", false);
        assert_eq!(off.manual_address.as_deref(), Some("100.64.0.10:50000"), "kept while not in use");
        assert_eq!(off.manual_target(), None);
        for bad in ["my-phone.tailnet.example", "100.64.0.10:0", "100.64.0.10:70000", "0.0.0.0", "  "] {
            let loaded = load(bad, true);
            assert_eq!((loaded.manual_address.as_deref(), loaded.use_manual_address), (None, false), "{bad}");
        }
    }

    #[test]
    fn manual_addresses_parse_like_suite_receive_sources() {
        let ok = |text: &str| parse_manual_address(text).unwrap().to_string();
        assert_eq!(ok("100.64.0.10"), "100.64.0.10:49000");
        assert_eq!(ok("100.64.0.10:50123"), "100.64.0.10:50123");
        assert_eq!(ok("192.168.1.20"), "192.168.1.20:49000");
        assert_eq!(ok("fd7a:115c:a1e0::10"), "[fd7a:115c:a1e0::10]:49000");
        assert_eq!(ok("[fd7a:115c:a1e0::10]"), "[fd7a:115c:a1e0::10]:49000");
        assert_eq!(ok("[fd7a:115c:a1e0::10]:50123"), "[fd7a:115c:a1e0::10]:50123");
        for bad in ["", "my-phone", "my-phone:49000", "100.64.0.10:", "100.64.0.10:port", "100.64.0.10:0", "100.64.0.10:65536",
            "0.0.0.0", "::", "224.0.0.1", "255.255.255.255", "100.64.0.300"]
        {
            assert!(parse_manual_address(bad).is_err(), "{bad} must be refused");
        }
        assert!(parse_manual_address("my-phone:49000").unwrap_err().contains("not resolved"));
        assert!(parse_manual_address("100.64.0.10:port").unwrap_err().contains("not a port"));
    }
}
