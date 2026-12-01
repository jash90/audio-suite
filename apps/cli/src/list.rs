//! `suite list`: Macs (`_macaudiosrc._tcp`) and receivers
//! (`_macaudiobridge._udp`) on the network, or the output devices.

use std::collections::BTreeMap;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use discovery::{BrowseEvent, Discovery, MdnsDiscovery, ServiceInstance, RECEIVER_SERVICE_TYPE, SOURCE_SERVICE_TYPE};

pub fn devices() -> Result<(), String> {
    let names = audio_io::output_device_names().map_err(|e| e.to_string())?;
    let default = audio_io::default_output_device_name();
    if names.is_empty() {
        println!("no output devices");
    }
    for name in names {
        let mark = if default.as_deref() == Some(name.as_str()) { "*" } else { " " };
        let note = if audio_io::is_bridge_virtual_device(&name) {
            "  (Mac Audio Bridge virtual device: never played to)"
        } else {
            ""
        };
        println!("{mark} {name}{note}");
    }
    if let Some(fallback) = audio_io::fallback_output_device_name() {
        println!("while the default is a Mac Audio Bridge device, `suite receive` plays to \"{fallback}\"");
    }
    Ok(())
}

fn describe(instance: &ServiceInstance) -> String {
    let addresses: Vec<String> = instance.addresses.iter().map(ToString::to_string).collect();
    let txt: Vec<String> = instance.txt.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(
        "{:<32} {}:{}  [{}]  {}",
        format!("\"{}\"", instance.instance_name),
        instance.host_name.trim_end_matches('.'),
        instance.port,
        addresses.join(", "),
        txt.join(" ")
    )
}

/// Browses both service types for `seconds` and prints what resolved.
pub fn services(seconds: f64) -> Result<(), String> {
    let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
    let kinds = [("mac", SOURCE_SERVICE_TYPE), ("receiver", RECEIVER_SERVICE_TYPE)];
    let mut browsers = Vec::new();
    for (label, service_type) in kinds {
        browsers.push((label, discovery.browse(service_type).map_err(|e| e.to_string())?));
    }
    eprintln!("browsing {SOURCE_SERVICE_TYPE} and {RECEIVER_SERVICE_TYPE} for {seconds} s ...");
    let mut found: BTreeMap<(&str, String), ServiceInstance> = BTreeMap::new();
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        for (label, events) in &browsers {
            loop {
                match events.recv_timeout(Duration::from_millis(20)) {
                    Ok(BrowseEvent::Resolved(instance)) => {
                        found.insert((label, instance.instance_name.clone()), instance);
                    }
                    Ok(BrowseEvent::Removed { instance_name, .. }) => {
                        found.remove(&(label, instance_name));
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }
    if found.is_empty() {
        println!("nothing found");
    }
    for ((label, _), instance) in &found {
        println!("{label:<9}{}", describe(instance));
    }
    Ok(())
}
