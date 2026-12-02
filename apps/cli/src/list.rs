//! `suite list`: Macs (`_macaudiosrc._tcp`) and receivers
//! (`_macaudiobridge._udp`) on the network, or the audio devices.

use std::collections::BTreeMap;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use discovery::{BrowseEvent, Discovery, MdnsDiscovery, ServiceInstance, RECEIVER_SERVICE_TYPE, SOURCE_SERVICE_TYPE};

pub fn devices() -> Result<(), String> {
    let outputs = audio_io::output_device_names().map_err(|e| e.to_string())?;
    let inputs = audio_io::input_device_names().map_err(|e| e.to_string())?;
    let lines = device_lines(
        &outputs,
        audio_io::default_output_device_name().as_deref(),
        &inputs,
        audio_io::default_input_device_name().as_deref(),
    );
    for line in lines {
        println!("{line}");
    }
    if let Some(fallback) = audio_io::fallback_output_device_name() {
        println!("while the default is a Mac Audio Bridge device, `suite receive` plays to \"{fallback}\"");
    }
    Ok(())
}

/// The device list: outputs (played to by `suite receive`, captured as a
/// loopback by `suite send --device`), then inputs (`suite send --device`);
/// `*` marks each default.
fn device_lines(outputs: &[String], default_output: Option<&str>, inputs: &[String], default_input: Option<&str>) -> Vec<String> {
    let mark = |name: &str, default: Option<&str>| if default == Some(name) { "*" } else { " " };
    let mut lines = vec!["output devices:".to_owned()];
    if outputs.is_empty() {
        lines.push("  none".to_owned());
    }
    for name in outputs {
        let note = if audio_io::is_bridge_virtual_device(name) {
            "  (Mac Audio Bridge virtual device: never played to)"
        } else {
            ""
        };
        lines.push(format!("{} {name}{note}", mark(name, default_output)));
    }
    lines.push("input devices:".to_owned());
    if inputs.is_empty() {
        lines.push("  none".to_owned());
    }
    for name in inputs {
        lines.push(format!("{} {name}", mark(name, default_input)));
    }
    lines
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

#[cfg(test)]
mod tests {
    use super::device_lines;

    #[test]
    fn devices_list_outputs_and_inputs_with_their_defaults() {
        let outputs = vec!["Speakers".to_owned(), "Headphones".to_owned()];
        let inputs = vec!["Microphone".to_owned()];
        assert_eq!(
            device_lines(&outputs, Some("Headphones"), &inputs, Some("Microphone")),
            ["output devices:", "  Speakers", "* Headphones", "input devices:", "* Microphone"]
        );
        assert_eq!(device_lines(&[], None, &[], None), ["output devices:", "  none", "input devices:", "  none"]);
    }
}
