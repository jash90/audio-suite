//! Windows: notification-only backend.
//!
//! Windows has no public API that drops the audio profile of a paired headphone
//! (`BluetoothSetServiceState` toggles services and needs the legacy Win32 Bluetooth stack;
//! it is out of scope). So this backend never disconnects: it asks the user to do it. The
//! device list comes from a [`DeviceLister`] the host provides (Windows.Devices.Bluetooth).

use super::{BtBackend, BtDeviceInfo};

pub trait DeviceLister {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo>;
}

/// Shows "headphones X are idle, disconnect them" to the user.
pub trait ManualDisconnectNotice {
    fn ask_user_to_disconnect(&self, name: &str, address: &str);
}

pub struct NotifyOnlyBackend<L, N> {
    pub lister: L,
    pub notice: N,
}

impl<L: DeviceLister, N: ManualDisconnectNotice> BtBackend for NotifyOnlyBackend<L, N> {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        self.lister.connected_audio_devices()
    }

    fn disconnect(&self, address: &str) -> bool {
        match self.lister.connected_audio_devices().into_iter().find(|d| d.address == address) {
            Some(d) => {
                self.notice.ask_user_to_disconnect(&d.name, &d.address);
                // Nothing was disconnected: no reconnect cooldown must start.
                false
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Lister;
    impl DeviceLister for Lister {
        fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
            vec![BtDeviceInfo { address: "aa".into(), name: "Buds".into(), is_connected: true }]
        }
    }
    #[derive(Default)]
    struct Notice(RefCell<Vec<String>>);
    impl ManualDisconnectNotice for Notice {
        fn ask_user_to_disconnect(&self, name: &str, _address: &str) {
            self.0.borrow_mut().push(name.to_string());
        }
    }

    #[test]
    fn disconnect_only_notifies_and_reports_false() {
        let b = NotifyOnlyBackend { lister: Lister, notice: Notice::default() };
        assert!(!b.disconnect("aa"));
        assert_eq!(*b.notice.0.borrow(), vec!["Buds".to_string()]);
        assert!(!b.disconnect("missing"));
        assert_eq!(b.notice.0.borrow().len(), 1);
    }
}
