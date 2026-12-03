//! Read-only check of the Core Audio backend: prints the process objects, the apps they group
//! into, and the output each app would be played to. Creates no tap and plays nothing.
//!
//! `cargo run -p app-audio --example list_apps`

#[cfg(target_os = "macos")]
fn main() {
    use app_audio::catalog::{choose_output, group_apps};
    use app_audio::macos::CoreAudioSystem;
    use app_audio::AudioSystem;

    let mut system = CoreAudioSystem::new();
    let snapshot = match system.snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    println!("{} process objects, default output {:?}", snapshot.processes.len(), snapshot.default_output);
    for device in &snapshot.devices {
        let refused = if device.refusal().is_some() { "  (refused)" } else { "" };
        println!(
            "device {:>4} {:>8.0} Hz  inputs {:?}  {}{refused}",
            device.id, device.sample_rate, device.input_streams, device.name
        );
    }
    for (key, app) in group_apps(&snapshot, std::process::id() as i32) {
        let output = choose_output(&app, &snapshot).map(|d| d.name.as_str()).unwrap_or("-");
        let playing = if app.running_output() { "playing" } else { "silent " };
        println!("{playing} {:<28} {:<40} -> {output}  objects {:?}", app.name, key, app.object_ids());
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("{}", app_audio::UNSUPPORTED);
}
