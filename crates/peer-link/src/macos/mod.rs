//! macOS adapters: the keychain as [`crate::KeyStore`] (the `keychain`
//! module, which iOS shares; re-exported here) and IOBluetooth as
//! [`crate::DeviceControl`]. Each splits into a thin system binding (the
//! only code that calls the OS) and the logic over it, which is unit-tested
//! against fakes. Tests never call the system bindings: the keychain could
//! prompt and IOBluetooth could raise the Bluetooth permission dialog or
//! drop a real device.

pub mod bluetooth;

pub use bluetooth::{BluetoothApi, IoBluetoothControl, SystemBluetooth};
pub use crate::keychain::{KeychainBackend, KeychainStore, SystemKeychain};
