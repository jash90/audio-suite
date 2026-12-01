//! Linux: [`BluezApi`] over the system bus with `zbus` (blocking API).
//!
//! Not unit-tested (needs a running bluetoothd); the logic on top is tested in `bluez` with a
//! fake. Needs live testing on a PipeWire/BlueZ machine.

use std::collections::HashMap;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::bluez::{BluezApi, BluezDevice};

const BLUEZ: &str = "org.bluez";
const DEVICE1: &str = "org.bluez.Device1";

type Properties = HashMap<String, OwnedValue>;
type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

pub struct ZbusBluez {
    conn: Connection,
}

impl ZbusBluez {
    pub fn connect_system() -> zbus::Result<Self> {
        Ok(Self { conn: Connection::system()? })
    }
}

fn string(props: &Properties, key: &str) -> Option<String> {
    props.get(key).and_then(|v| String::try_from(v.try_clone().ok()?).ok())
}

fn boolean(props: &Properties, key: &str) -> bool {
    props.get(key).and_then(|v| bool::try_from(v.try_clone().ok()?).ok()).unwrap_or(false)
}

fn class(props: &Properties) -> Option<u32> {
    props.get("Class").and_then(|v| u32::try_from(v.try_clone().ok()?).ok())
}

impl BluezApi for ZbusBluez {
    fn devices(&self) -> Vec<BluezDevice> {
        let objects: zbus::Result<ManagedObjects> = Proxy::new(&self.conn, BLUEZ, "/", "org.freedesktop.DBus.ObjectManager")
            .and_then(|p| p.call("GetManagedObjects", &()));
        let Ok(objects) = objects else { return Vec::new() };
        objects
            .into_iter()
            .filter_map(|(path, ifaces)| {
                let props = ifaces.get(DEVICE1)?;
                Some(BluezDevice {
                    path: path.to_string(),
                    address: string(props, "Address")?,
                    name: string(props, "Name"),
                    alias: string(props, "Alias"),
                    class: class(props),
                    paired: boolean(props, "Paired"),
                    connected: boolean(props, "Connected"),
                })
            })
            .collect()
    }

    fn disconnect(&self, path: &str) -> Result<(), String> {
        Proxy::new(&self.conn, BLUEZ, path.to_owned(), DEVICE1)
            .and_then(|p| p.call::<_, _, ()>("Disconnect", &()))
            .map_err(|e| e.to_string())
    }
}
