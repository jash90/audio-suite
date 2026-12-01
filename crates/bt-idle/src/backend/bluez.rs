//! BlueZ backend logic, independent of D-Bus so it is testable anywhere.
//!
//! [`BluezApi`] is the thin D-Bus seam (`ObjectManager.GetManagedObjects` flattened to
//! [`BluezDevice`], and `org.bluez.Device1.Disconnect`); `bluez_zbus` implements it on Linux
//! with `zbus`. The audio-class rule is the same as macOS (major device class 0x04).

use super::{BtBackend, BtDeviceInfo, DisconnectOutcome};

/// One `org.bluez.Device1` object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluezDevice {
    /// Object path, e.g. `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF`.
    pub path: String,
    pub address: String,
    pub name: Option<String>,
    pub alias: Option<String>,
    /// `Class` property (absent for LE-only devices).
    pub class: Option<u32>,
    pub paired: bool,
    pub connected: bool,
}

pub trait BluezApi {
    fn devices(&self) -> Vec<BluezDevice>;
    /// Calls `Device1.Disconnect` on `path`; `Err` carries the D-Bus error text.
    fn disconnect(&self, path: &str) -> Result<(), String>;
}

/// Bluetooth major device class 0x04 = Audio/Video (same as `BluetoothManager.isAudio`).
pub fn is_audio_class(class: u32) -> bool {
    (class >> 8) & 0x1F == 0x04
}

pub struct BluezBackend<A> {
    api: A,
}

impl<A: BluezApi> BluezBackend<A> {
    pub fn new(api: A) -> Self {
        Self { api }
    }

    fn paired_audio(&self) -> Vec<BluezDevice> {
        self.api
            .devices()
            .into_iter()
            .filter(|d| d.paired && d.class.is_some_and(is_audio_class))
            .collect()
    }
}

impl<A: BluezApi> BtBackend for BluezBackend<A> {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.paired_audio()
            .into_iter()
            .filter(|d| d.connected)
            .map(|d| BtDeviceInfo {
                name: d.alias.or(d.name).unwrap_or_else(|| d.address.clone()),
                address: d.address,
                is_connected: true,
            })
            .collect()
    }

    fn disconnect(&self, address: &str) -> bool {
        self.disconnect_outcome(address).is_success()
    }

    fn disconnect_outcome(&self, address: &str) -> DisconnectOutcome {
        // Swift: not found -> false; already disconnected -> false; else the OS result.
        match self.paired_audio().into_iter().find(|d| d.address.eq_ignore_ascii_case(address)) {
            None => DisconnectOutcome::NotFound,
            Some(d) if !d.connected => DisconnectOutcome::NotConnected,
            Some(d) => match self.api.disconnect(&d.path) {
                Ok(()) => DisconnectOutcome::Success,
                Err(why) => DisconnectOutcome::Failed(format!("Device1.Disconnect: {why}")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        devices: Vec<BluezDevice>,
        calls: RefCell<Vec<String>>,
        ok: bool,
    }
    impl BluezApi for Fake {
        fn devices(&self) -> Vec<BluezDevice> {
            self.devices.clone()
        }
        fn disconnect(&self, path: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(path.to_string());
            if self.ok { Ok(()) } else { Err("org.bluez.Error.Failed".to_owned()) }
        }
    }

    fn dev(addr: &str, class: Option<u32>, paired: bool, connected: bool) -> BluezDevice {
        BluezDevice {
            path: format!("/org/bluez/hci0/dev_{}", addr.replace(':', "_")),
            address: addr.into(),
            name: Some(format!("name-{addr}")),
            alias: None,
            class,
            paired,
            connected,
        }
    }

    fn fake(devices: Vec<BluezDevice>, ok: bool) -> BluezBackend<Fake> {
        BluezBackend::new(Fake { devices, calls: RefCell::default(), ok })
    }

    #[test]
    fn audio_class_is_major_0x04() {
        assert!(is_audio_class(0x240404)); // headset
        assert!(is_audio_class(0x240418));
        assert!(!is_audio_class(0x5A020C)); // phone
        assert!(!is_audio_class(0x002540)); // keyboard
    }

    #[test]
    fn lists_only_paired_connected_audio_devices() {
        let b = fake(
            vec![
                dev("AA:00", Some(0x240404), true, true),
                dev("BB:00", Some(0x240404), true, false), // disconnected
                dev("CC:00", Some(0x5A020C), true, true),  // phone
                dev("DD:00", Some(0x240404), false, true), // not paired
                dev("EE:00", None, true, true),            // LE, no class
            ],
            true,
        );
        let list = b.connected_audio_devices();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].address, "AA:00");
        assert_eq!(list[0].name, "name-AA:00");
    }

    #[test]
    fn alias_wins_over_name_and_address_is_last_resort() {
        let mut d = dev("AA:00", Some(0x240404), true, true);
        d.alias = Some("My Buds".into());
        assert_eq!(fake(vec![d.clone()], true).connected_audio_devices()[0].name, "My Buds");
        d.alias = None;
        d.name = None;
        assert_eq!(fake(vec![d], true).connected_audio_devices()[0].name, "AA:00");
    }

    #[test]
    fn disconnect_calls_device1_disconnect_on_the_object_path() {
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, true)], true);
        assert!(b.disconnect("aa:bb"));
        assert_eq!(*b.api.calls.borrow(), vec!["/org/bluez/hci0/dev_AA_BB".to_string()]);
    }

    #[test]
    fn disconnect_reports_false_when_missing_already_down_or_dbus_error() {
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, false)], true);
        assert!(!b.disconnect("AA:BB")); // already disconnected
        assert!(!b.disconnect("ZZ:ZZ")); // unknown
        assert!(b.api.calls.borrow().is_empty());
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, true)], false);
        assert!(!b.disconnect("AA:BB")); // D-Bus error
    }

    #[test]
    fn disconnect_outcome_names_the_reason() {
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, true)], false);
        assert_eq!(b.disconnect_outcome("ZZ:ZZ"), DisconnectOutcome::NotFound);
        assert_eq!(b.disconnect_outcome("AA:BB"), DisconnectOutcome::Failed("Device1.Disconnect: org.bluez.Error.Failed".into()));
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, false)], true);
        assert_eq!(b.disconnect_outcome("AA:BB"), DisconnectOutcome::NotConnected);
        let b = fake(vec![dev("AA:BB", Some(0x240404), true, true)], true);
        assert_eq!(b.disconnect_outcome("AA:BB"), DisconnectOutcome::Success);
    }
}
