#![cfg(target_os = "macos")]

use app_audio::{macos::CoreAudioSystem, service::AppAudioService, MemoryAppSettingsStore, Mixer};
use std::process::{self, Command};
use std::time::Duration;

#[test]
#[ignore = "requires a Mac with a working output and no other afplay process"]
fn detects_local_playback_without_a_tap_or_sender() {
    let mixer = Mixer::new(CoreAudioSystem::new(), MemoryAppSettingsStore::default(), process::id() as i32);
    let service = AppAudioService::start(mixer).unwrap();
    let mut player = Command::new("/usr/bin/afplay")
        .args(["-v", "0", "/System/Library/Sounds/Glass.aiff"])
        .spawn()
        .unwrap();
    let mut detected = false;
    while player.try_wait().unwrap().is_none() {
        detected |= service.view().apps.iter().any(|a| a.name == "afplay" && a.playing && !a.processing);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(player.wait().unwrap().success());
    assert!(detected, "local output was missed, notice = {:?}", service.view().notice);
    for _ in 0..60 {
        if !service.view().apps.iter().any(|a| a.name == "afplay" && a.playing) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("afplay still marked active after it exited");
}
