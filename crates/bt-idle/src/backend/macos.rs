//! macOS: `IOBluetoothDevice` through `objc2` (no bindings crate, four messages).
//!
//! `pairedDevices` / `addressString` / `isConnected` / `classOfDevice` / `closeConnection` are the
//! exact calls `BluetoothManager.swift` makes. IOBluetooth is linked as a framework. It needs
//! the Bluetooth privacy permission on the first call (TCC prompt); that is live-test territory.

use objc2::{msg_send, Message};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSString};

use super::bluez::is_audio_class;
use super::{BtBackend, BtDeviceInfo, DisconnectOutcome};

#[link(name = "IOBluetooth", kind = "framework")]
extern "C" {}

const IO_RETURN_SUCCESS: i32 = 0;

#[derive(Debug, Default, Clone, Copy)]
pub struct MacBluetooth;

fn paired_devices() -> Vec<Retained<AnyObject>> {
    let Some(class) = AnyClass::get(c"IOBluetoothDevice") else { return Vec::new() };
    // SAFETY: `+[IOBluetoothDevice pairedDevices]` returns NSArray<IOBluetoothDevice *> or nil.
    let array: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class, pairedDevices] };
    array.map(|a| a.to_vec()).unwrap_or_default().into_iter().map(|d| d.retain()).collect()
}

fn address(device: &AnyObject) -> Option<String> {
    // SAFETY: `addressString` returns NSString or nil.
    let s: Option<Retained<NSString>> = unsafe { msg_send![device, addressString] };
    s.map(|s| s.to_string())
}

fn is_connected(device: &AnyObject) -> bool {
    // SAFETY: `isConnected` returns BOOL.
    unsafe { msg_send![device, isConnected] }
}

fn is_audio(device: &AnyObject) -> bool {
    // SAFETY: `classOfDevice` returns BluetoothClassOfDevice (u32).
    let cod: u32 = unsafe { msg_send![device, classOfDevice] };
    is_audio_class(cod)
}

fn name(device: &AnyObject) -> Option<String> {
    // SAFETY: `name` returns NSString or nil.
    let s: Option<Retained<NSString>> = unsafe { msg_send![device, name] };
    s.map(|s| s.to_string())
}

impl BtBackend for MacBluetooth {
    fn connected_audio_devices(&self) -> Vec<BtDeviceInfo> {
        paired_devices()
            .iter()
            .filter(|d| is_audio(d))
            .filter_map(|d| {
                let address = address(d)?;
                Some(BtDeviceInfo { name: name(d).unwrap_or_else(|| address.clone()), address, is_connected: is_connected(d) })
            })
            .filter(|d| d.is_connected)
            .collect()
    }

    fn disconnect(&self, addr: &str) -> bool {
        self.disconnect_outcome(addr).is_success()
    }

    fn disconnect_outcome(&self, addr: &str) -> DisconnectOutcome {
        let devices = paired_devices();
        let Some(device) = devices.iter().find(|d| address(d).as_deref() == Some(addr)) else { return DisconnectOutcome::NotFound };
        if !is_connected(device) {
            return DisconnectOutcome::NotConnected;
        }
        // SAFETY: `closeConnection` returns IOReturn (i32).
        let result: i32 = unsafe { msg_send![&**device, closeConnection] };
        if result == IO_RETURN_SUCCESS {
            DisconnectOutcome::Success
        } else {
            DisconnectOutcome::Failed(format!("closeConnection returned IOReturn {result:#010x}"))
        }
    }
}
