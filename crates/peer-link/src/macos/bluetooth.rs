//! IOBluetooth device control (`docs/m8-spec.md`, section 2.1): release is
//! `-closeConnection`, take-over is `-openConnection`, both on the baseband
//! link of a paired device found by address. No private API: unpairing,
//! link keys and profile selection are not available here.

use crate::device::{DeviceAddress, DeviceControl, DeviceError, DeviceInfo, DeviceKind};

/// Raw facts and calls for one device; the system binding implements it
/// with IOBluetooth, tests with a fake.
pub trait BluetoothApi: Send + Sync {
    /// Paired devices: address, name, major device class.
    fn paired(&self) -> Vec<(DeviceAddress, String, u32)>;
    /// `None` when the system has no object for the address.
    fn is_paired(&self, address: DeviceAddress) -> Option<bool>;
    fn is_connected(&self, address: DeviceAddress) -> Option<bool>;
    fn name_and_class(&self, address: DeviceAddress) -> Option<(String, u32)>;
    /// `-openConnection`; returns the `IOReturn`.
    fn open_connection(&self, address: DeviceAddress) -> i32;
    /// `-closeConnection`; returns the `IOReturn`.
    fn close_connection(&self, address: DeviceAddress) -> i32;
    /// The host controller's power state is on.
    fn powered(&self) -> bool;
}

/// [`DeviceControl`] over a [`BluetoothApi`].
pub struct IoBluetoothControl<A> {
    api: A,
}

impl<A: BluetoothApi> IoBluetoothControl<A> {
    pub fn new(api: A) -> Self {
        Self { api }
    }
}

impl IoBluetoothControl<SystemBluetooth> {
    pub fn system() -> Self {
        Self::new(SystemBluetooth)
    }
}

const IO_RETURN_SUCCESS: i32 = 0;

impl<A: BluetoothApi> DeviceControl for IoBluetoothControl<A> {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(self
            .api
            .paired()
            .into_iter()
            .map(|(address, name, major)| DeviceInfo {
                address,
                name,
                kind: DeviceKind::from_major_class(major),
                paired: true,
                connected: self.api.is_connected(address).unwrap_or(false),
            })
            .collect())
    }

    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        let (name, major) = self.api.name_and_class(address).ok_or(DeviceError::Unknown)?;
        Ok(DeviceInfo {
            address,
            name,
            kind: DeviceKind::from_major_class(major),
            paired: self.api.is_paired(address).ok_or(DeviceError::Unknown)?,
            connected: self.api.is_connected(address).ok_or(DeviceError::Unknown)?,
        })
    }

    fn powered(&self) -> bool {
        self.api.powered()
    }

    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        // With Bluetooth off `-openConnection` waits out its whole page
        // timeout (about 20 s) and then fails: say so at once instead.
        if !self.api.powered() {
            return Err(DeviceError::PoweredOff);
        }
        if !self.api.is_paired(address).ok_or(DeviceError::Unknown)? {
            return Err(DeviceError::NotPaired);
        }
        if self.api.is_connected(address) == Some(true) {
            log::info!("connect {address}: already connected");
            return Ok(());
        }
        let begun = std::time::Instant::now();
        let status = self.api.open_connection(address);
        let connected = self.api.is_connected(address);
        log::info!("openConnection {address}: status {status:#x} after {} ms, connected now {connected:?}", begun.elapsed().as_millis());
        // Since 10.7 an existing connection is reported as an error; check
        // the state instead of decoding that status.
        if status == IO_RETURN_SUCCESS || connected == Some(true) {
            Ok(())
        } else {
            Err(DeviceError::Os(status))
        }
    }

    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        match self.api.is_connected(address) {
            None => return Err(DeviceError::Unknown),
            Some(false) => return Err(DeviceError::NotConnected),
            Some(true) => {}
        }
        let begun = std::time::Instant::now();
        let status = self.api.close_connection(address);
        let connected = self.api.is_connected(address);
        log::info!("closeConnection {address}: status {status:#x} after {} ms, connected now {connected:?}", begun.elapsed().as_millis());
        if status == IO_RETURN_SUCCESS || connected == Some(false) {
            Ok(())
        } else {
            Err(DeviceError::Os(status))
        }
    }
}

/// The real IOBluetooth framework (objc2 bindings). Never used by tests.
pub struct SystemBluetooth;

mod system {
    use objc2::rc::Retained;
    use objc2_foundation::NSString;
    use objc2_io_bluetooth::{BluetoothHCIPowerState, IOBluetoothDevice, IOBluetoothHostController};

    use super::{BluetoothApi, SystemBluetooth};
    use crate::device::DeviceAddress;

    fn device(address: DeviceAddress) -> Option<Retained<IOBluetoothDevice>> {
        let text = NSString::from_str(&address.to_string());
        // SAFETY: a valid NSString in the documented xx:xx:xx:xx:xx:xx form.
        unsafe { IOBluetoothDevice::deviceWithAddressString(Some(&text)) }
    }

    fn address_of(dev: &IOBluetoothDevice) -> Option<DeviceAddress> {
        // SAFETY: plain getter on a live device object.
        let text = unsafe { dev.addressString() }?;
        text.to_string().parse().ok()
    }

    /// `-name` is nil until a remote name request completed, and the
    /// binding types it as non-null; `-nameOrAddress` is nullable and falls
    /// back to the address.
    fn display_name(dev: &IOBluetoothDevice) -> String {
        // SAFETY: plain getter on a live device object.
        unsafe { dev.nameOrAddress() }.map(|n| n.to_string()).unwrap_or_default()
    }

    fn class_major(dev: &IOBluetoothDevice) -> u32 {
        // SAFETY: plain getter on a live device object.
        unsafe { dev.deviceClassMajor() }
    }

    impl BluetoothApi for SystemBluetooth {
        fn paired(&self) -> Vec<(DeviceAddress, String, u32)> {
            // SAFETY: class method without arguments.
            let Some(array) = (unsafe { IOBluetoothDevice::pairedDevices() }) else { return Vec::new() };
            array
                .iter()
                .filter_map(|obj| obj.downcast::<IOBluetoothDevice>().ok())
                .filter_map(|dev| {
                    let address = address_of(&dev)?;
                    Some((address, display_name(&dev), class_major(&dev)))
                })
                .collect()
        }

        fn is_paired(&self, address: DeviceAddress) -> Option<bool> {
            // SAFETY: plain getter on a live device object.
            device(address).map(|d| unsafe { d.isPaired() })
        }

        fn is_connected(&self, address: DeviceAddress) -> Option<bool> {
            // SAFETY: plain getter on a live device object.
            device(address).map(|d| unsafe { d.isConnected() })
        }

        fn name_and_class(&self, address: DeviceAddress) -> Option<(String, u32)> {
            device(address).map(|d| (display_name(&d), class_major(&d)))
        }

        fn open_connection(&self, address: DeviceAddress) -> i32 {
            // SAFETY: synchronous call on a live device object; blocks up to
            // the default page timeout.
            device(address).map_or(-1, |d| unsafe { d.openConnection() })
        }

        fn close_connection(&self, address: DeviceAddress) -> i32 {
            // SAFETY: synchronous call on a live device object.
            device(address).map_or(-1, |d| unsafe { d.closeConnection() })
        }

        fn powered(&self) -> bool {
            // SAFETY: class method without arguments, then a plain getter
            // on the controller it returns. No controller: no Bluetooth.
            unsafe { IOBluetoothHostController::defaultController() }
                .is_some_and(|c| unsafe { c.powerState() } == BluetoothHCIPowerState::ON)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;

    /// Scripted IOBluetooth: per address (paired, connected, name, class),
    /// status codes for open/close, and whether a call changes the state.
    #[derive(Default)]
    struct FakeApi {
        devices: Mutex<BTreeMap<DeviceAddress, (bool, bool, String, u32)>>,
        open_status: Mutex<i32>,
        close_status: Mutex<i32>,
        open_connects: Mutex<bool>,
        calls: Mutex<Vec<&'static str>>,
        powered_off: Mutex<bool>,
    }

    const KB: DeviceAddress = DeviceAddress([0, 0, 0, 0, 0, 1]);
    const HP: DeviceAddress = DeviceAddress([0, 0, 0, 0, 0, 2]);

    impl FakeApi {
        fn with(devices: &[(DeviceAddress, bool, bool, &str, u32)]) -> Self {
            let fake = FakeApi::default();
            *fake.open_connects.lock().unwrap() = true;
            for &(a, p, c, n, k) in devices {
                fake.devices.lock().unwrap().insert(a, (p, c, n.to_owned(), k));
            }
            fake
        }
    }

    impl BluetoothApi for FakeApi {
        fn paired(&self) -> Vec<(DeviceAddress, String, u32)> {
            self.devices.lock().unwrap().iter().filter(|(_, d)| d.0).map(|(a, d)| (*a, d.2.clone(), d.3)).collect()
        }
        fn is_paired(&self, a: DeviceAddress) -> Option<bool> {
            self.devices.lock().unwrap().get(&a).map(|d| d.0)
        }
        fn is_connected(&self, a: DeviceAddress) -> Option<bool> {
            self.devices.lock().unwrap().get(&a).map(|d| d.1)
        }
        fn name_and_class(&self, a: DeviceAddress) -> Option<(String, u32)> {
            self.devices.lock().unwrap().get(&a).map(|d| (d.2.clone(), d.3))
        }
        fn open_connection(&self, a: DeviceAddress) -> i32 {
            self.calls.lock().unwrap().push("open");
            if *self.open_connects.lock().unwrap() {
                if let Some(d) = self.devices.lock().unwrap().get_mut(&a) {
                    d.1 = true;
                }
            }
            *self.open_status.lock().unwrap()
        }
        fn powered(&self) -> bool {
            !*self.powered_off.lock().unwrap()
        }
        fn close_connection(&self, a: DeviceAddress) -> i32 {
            self.calls.lock().unwrap().push("close");
            let status = *self.close_status.lock().unwrap();
            if status == 0 {
                if let Some(d) = self.devices.lock().unwrap().get_mut(&a) {
                    d.1 = false;
                }
            }
            status
        }
    }

    fn control(devices: &[(DeviceAddress, bool, bool, &str, u32)]) -> IoBluetoothControl<FakeApi> {
        IoBluetoothControl::new(FakeApi::with(devices))
    }

    #[test]
    fn lists_paired_devices_with_kinds() {
        let c = control(&[(KB, true, true, "Magic Keyboard", 0x05), (HP, true, false, "Headphones", 0x04), (DeviceAddress([9; 6]), false, false, "Nearby", 0x01)]);
        let list = c.paired_devices().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].kind, list[0].connected), (DeviceKind::Hid, true));
        assert_eq!((list[1].kind, list[1].connected), (DeviceKind::Audio, false));
        assert_eq!(c.device(DeviceAddress([7; 6])), Err(DeviceError::Unknown));
    }

    #[test]
    fn connect_rules() {
        let c = control(&[(KB, true, false, "K", 5), (HP, false, false, "H", 4)]);
        assert_eq!(c.connect(HP), Err(DeviceError::NotPaired));
        assert_eq!(c.connect(DeviceAddress([7; 6])), Err(DeviceError::Unknown));
        c.connect(KB).unwrap();
        // Already connected: success without calling the radio again.
        c.connect(KB).unwrap();
        assert_eq!(*c.api.calls.lock().unwrap(), vec!["open"]);
    }

    #[test]
    fn connect_counts_connection_exists_as_success_and_reports_real_failures() {
        let c = control(&[(KB, true, false, "K", 5)]);
        *c.api.open_status.lock().unwrap() = 0x2bc; // some error, but the link came up
        c.connect(KB).unwrap();
        let c = control(&[(KB, true, false, "K", 5)]);
        *c.api.open_status.lock().unwrap() = -536_870_186;
        *c.api.open_connects.lock().unwrap() = false;
        assert_eq!(c.connect(KB), Err(DeviceError::Os(-536_870_186)));
    }

    #[test]
    fn with_bluetooth_off_a_connect_fails_at_once_without_calling_the_radio() {
        let c = control(&[(KB, true, false, "K", 5)]);
        *c.api.powered_off.lock().unwrap() = true;
        assert!(!c.powered());
        assert_eq!(c.connect(KB), Err(DeviceError::PoweredOff));
        assert!(c.api.calls.lock().unwrap().is_empty(), "no -openConnection");
        *c.api.powered_off.lock().unwrap() = false;
        c.connect(KB).unwrap();
    }

    #[test]
    fn disconnect_rules() {
        let c = control(&[(KB, true, true, "K", 5), (HP, true, false, "H", 4)]);
        assert_eq!(c.disconnect(HP), Err(DeviceError::NotConnected));
        assert_eq!(c.disconnect(DeviceAddress([7; 6])), Err(DeviceError::Unknown));
        c.disconnect(KB).unwrap();
        assert_eq!(c.api.is_connected(KB), Some(false));
        let c = control(&[(KB, true, true, "K", 5)]);
        *c.api.close_status.lock().unwrap() = -1;
        assert_eq!(c.disconnect(KB), Err(DeviceError::Os(-1)));
    }
}
