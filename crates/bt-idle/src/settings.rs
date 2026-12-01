//! Settings model. Port of `SettingsStore.swift` (`GlobalSettings`, `DeviceSettings`, `AppRule`).
//!
//! JSON keys keep the Swift camelCase names so a settings file written by the macOS app loads as is.
//! Missing keys fall back to defaults (the Swift custom `init(from:)`), so one added field never
//! resets stored devices.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSettings {
    pub address: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_timeout_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRule {
    pub bundle_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GlobalSettings {
    pub global_timeout_seconds: f64,
    pub pre_disconnect_grace_seconds: f64,
    pub snooze_on_cancel_seconds: f64,
    pub whitelist_apps: Vec<AppRule>,
    pub devices: Vec<DeviceSettings>,
    pub notifications_enabled: bool,
    pub notification_sound_enabled: bool,
    pub playback_confirm_seconds: f64,
    pub reconnect_cooldown_seconds: f64,
    pub pause_on_sleep: bool,
    pub disconnect_on_sleep: bool,
    pub auto_check_for_updates: bool,
    /// Seconds since the Apple reference date (Swift `Date` default coding).
    pub last_update_check: Option<f64>,
    pub last_notified_update_version: Option<String>,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            global_timeout_seconds: 600.0,
            pre_disconnect_grace_seconds: 30.0,
            snooze_on_cancel_seconds: 300.0,
            whitelist_apps: Vec::new(),
            devices: Vec::new(),
            notifications_enabled: true,
            notification_sound_enabled: false,
            playback_confirm_seconds: 6.0,
            reconnect_cooldown_seconds: 60.0,
            pause_on_sleep: true,
            disconnect_on_sleep: false,
            auto_check_for_updates: true,
            last_update_check: None,
            last_notified_update_version: None,
        }
    }
}

impl GlobalSettings {
    pub fn device_settings(&self, address: &str) -> Option<&DeviceSettings> {
        self.devices.iter().find(|d| d.address == address)
    }

    pub fn upsert_device(&mut self, device: DeviceSettings) {
        match self.devices.iter_mut().find(|d| d.address == device.address) {
            Some(existing) => {
                if *existing != device {
                    *existing = device;
                }
            }
            None => self.devices.push(device),
        }
    }

    pub fn set_device_enabled(&mut self, address: &str, enabled: bool) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.address == address) {
            d.enabled = enabled;
        }
    }

    pub fn set_device_timeout(&mut self, address: &str, timeout: Option<f64>) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.address == address) {
            d.custom_timeout_seconds = timeout;
        }
    }

    /// Per-device exception first, then the global timeout.
    pub fn effective_timeout(&self, address: &str) -> f64 {
        self.device_settings(address)
            .and_then(|d| d.custom_timeout_seconds)
            .unwrap_or(self.global_timeout_seconds)
    }

    /// A device with no stored entry is monitored.
    pub fn is_monitored(&self, address: &str) -> bool {
        self.device_settings(address).map_or(true, |d| d.enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(address: &str, enabled: bool, timeout: Option<f64>) -> DeviceSettings {
        DeviceSettings {
            address: address.into(),
            name: address.into(),
            enabled,
            custom_timeout_seconds: timeout,
        }
    }

    /// UpdateCheckerTests.testOldSettingsFileKeepsValuesAndGetsUpdateDefaults
    #[test]
    fn old_settings_file_keeps_values_and_gets_defaults() {
        let old = r#"{"globalTimeoutSeconds": 900, "devices": [{"address": "aa", "name": "X", "enabled": false}]}"#;
        let s: GlobalSettings = serde_json::from_str(old).unwrap();
        assert_eq!(s.global_timeout_seconds, 900.0);
        assert_eq!(s.devices.len(), 1);
        assert!(s.auto_check_for_updates);
        assert_eq!(s.last_update_check, None);
        assert_eq!(s.last_notified_update_version, None);
        assert_eq!(s.pre_disconnect_grace_seconds, 30.0);
    }

    /// UpdateCheckerTests.testUpdateFieldsRoundTrip
    #[test]
    fn update_fields_round_trip() {
        let s = GlobalSettings {
            auto_check_for_updates: false,
            last_update_check: Some(1_800_000_000.0),
            last_notified_update_version: Some("1.3.0".into()),
            ..GlobalSettings::default()
        };
        let decoded: GlobalSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(decoded, s);
    }

    #[test]
    fn defaults_match_swift() {
        let s = GlobalSettings::default();
        assert_eq!(
            (s.global_timeout_seconds, s.pre_disconnect_grace_seconds, s.snooze_on_cancel_seconds),
            (600.0, 30.0, 300.0)
        );
        assert_eq!((s.playback_confirm_seconds, s.reconnect_cooldown_seconds), (6.0, 60.0));
        assert!(s.pause_on_sleep && !s.disconnect_on_sleep && s.notifications_enabled && !s.notification_sound_enabled);
    }

    #[test]
    fn effective_timeout_prefers_device_exception() {
        let mut s = GlobalSettings::default();
        s.upsert_device(dev("a", true, Some(120.0)));
        s.upsert_device(dev("b", true, None));
        assert_eq!(s.effective_timeout("a"), 120.0);
        assert_eq!(s.effective_timeout("b"), 600.0);
        assert_eq!(s.effective_timeout("unknown"), 600.0);
        s.set_device_timeout("a", None);
        assert_eq!(s.effective_timeout("a"), 600.0);
    }

    #[test]
    fn unknown_device_is_monitored_and_disabled_is_not() {
        let mut s = GlobalSettings::default();
        assert!(s.is_monitored("x"));
        s.upsert_device(dev("x", true, None));
        s.set_device_enabled("x", false);
        assert!(!s.is_monitored("x"));
        s.set_device_enabled("missing", false); // no-op
        assert_eq!(s.devices.len(), 1);
    }

    #[test]
    fn upsert_replaces_by_address() {
        let mut s = GlobalSettings::default();
        s.upsert_device(dev("x", true, None));
        s.upsert_device(dev("x", false, Some(5.0)));
        assert_eq!(s.devices.len(), 1);
        assert_eq!(s.devices[0], dev("x", false, Some(5.0)));
    }
}
