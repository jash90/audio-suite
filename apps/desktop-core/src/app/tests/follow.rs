//! Automatic mode ("Stream when the Mac's output is iPhone (Mac Audio
//! Bridge)") through the command layer, over the fake engine.

use bridge_engine::output_restore::OutputDeviceInfo;

use super::*;

fn core_with(bridge: BridgeOutput, settings: Settings) -> (Core, MemoryStore) {
    let store = MemoryStore { initial: settings, ..MemoryStore::default() };
    let engine = FakeEngine { bridge: Some(bridge), ..FakeEngine::default() };
    (AppCore::new(engine, store.clone(), FakeLogin::default()), store)
}

fn starts(core: &Core) -> Vec<&String> {
    core.engine().calls.iter().filter(|c| c.starts_with("start_sender")).collect()
}

fn airpods() -> OutputDeviceInfo {
    OutputDeviceInfo::new("AA-BB-CC:output", "AirPods", false)
}

#[test]
fn launch_starts_the_automatic_sender_with_the_driver_and_the_remembered_output() {
    let mut settings = Settings::default();
    settings.set_remembered_output(Some(&airpods()));
    let (mut core, _) = core_with(BridgeOutput::Present, settings);
    assert!(core.engine().calls.is_empty(), "creating the core starts nothing");
    core.launch();
    let started = starts(&core);
    assert_eq!(started.len(), 1);
    assert!(started[0].contains("follow_output: true"), "{}", started[0]);
    assert!(started[0].contains("device: None"));
    assert!(started[0].contains("AirPods"), "the remembered output goes to the engine");
    let state = core.state();
    assert!(state.sender.follow_supported);
    let follow = state.sender.follow.expect("automatic mode");
    assert!(!follow.output_is_ours);
    assert_eq!(follow.output_name.as_deref(), Some("MacBook Pro Speakers"));
    assert_eq!(follow.previous_output.as_deref(), Some("AirPods"));
    assert_eq!(state.sender.follow_note, None);
    assert_eq!(starts(&core).len(), 1, "polls do not start it again");
}

#[test]
fn without_the_driver_it_falls_back_to_manual_and_picks_the_driver_up_later() {
    let (mut core, _) = core_with(BridgeOutput::Missing, Settings::default());
    core.launch();
    assert!(starts(&core).is_empty());
    let state = core.state();
    assert!(state.sender.follow.is_none());
    assert!(state.sender.follow_note.as_deref().is_some_and(|n| n.contains("audio driver")));
    // Manual mode works meanwhile.
    core.start_sending(None).unwrap();
    assert!(core.state().sender.running);
    // The driver installed from the window: the next poll gives automatic
    // mode the sender.
    core.engine.bridge = Some(BridgeOutput::Present);
    let state = core.state();
    assert!(state.sender.follow.is_some());
    let calls = &core.engine().calls;
    assert_eq!(calls[calls.len() - 2], "stop_sender");
    assert!(calls[calls.len() - 1].contains("follow_output: true"));
}

#[test]
fn other_platforms_never_see_the_toggle() {
    let (mut core, _) = core_with(BridgeOutput::Unsupported, Settings::default());
    core.launch();
    let state = core.state();
    assert!(!state.sender.follow_supported);
    assert!(state.sender.follow.is_none() && state.sender.follow_note.is_none());
    assert!(core.engine().calls.is_empty());
}

#[test]
fn the_toggle_stops_and_starts_the_automatic_sender_and_is_saved() {
    let (mut core, store) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    let state = core.set_follow_output(false).unwrap();
    assert!(!saved(&store).follow_output);
    assert!(!state.sender.running, "off: nothing streams until Start");
    assert_eq!(core.engine().calls.last().unwrap(), "stop_sender");
    assert!(state.sender.follow.is_none() && state.sender.follow_note.is_none());
    assert!(core.engine().output_actions.is_empty(), "the output was not the bridge: left alone");
    core.start_sending(None).unwrap();
    let state = core.set_follow_output(true).unwrap();
    assert!(saved(&store).follow_output);
    assert!(state.sender.follow.is_some(), "the manual sender gave way");
    assert_eq!(starts(&core).len(), 3);
}

#[test]
fn now_playing_buttons_work_while_the_automatic_sender_waits() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    // The output is not the bridge: nothing streams, but the sender (and
    // its media system) runs.
    assert!(core.state().sender.follow.is_some_and(|f| !f.output_is_ours));
    core.media_command(MediaCommand::TogglePlayPause).unwrap();
    assert_eq!(core.engine().calls.last().unwrap(), "sender_media TogglePlayPause");
}

#[test]
fn manual_sender_commands_are_refused_in_automatic_mode() {
    let (mut core, store) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    assert!(core.start_sending(None).unwrap_err().contains("Automatic streaming is on"));
    assert!(core.stop_sending().is_err());
    // The bridge is what automatic mode captures: picking it changes nothing.
    core.set_capture_device(Some("iPhone (Mac Audio Bridge)".into())).unwrap();
    assert!(saved(&store).follow_output);
    assert_eq!(starts(&core).len(), 1, "no restart");
    // Volume and mute go to the engine, which writes the bridge's own.
    core.set_sender_volume(0.3).unwrap();
    core.set_sender_muted(true).unwrap();
    let calls = &core.engine().calls;
    assert!(calls.contains(&"sender_command SetVolume(0.3)".to_owned()));
    assert!(calls.contains(&"sender_command SetMuted(true)".to_owned()));
}

#[test]
fn the_output_buttons_reach_the_engine_only_in_automatic_mode() {
    let (mut manual, _) = core_with(BridgeOutput::Missing, Settings::default());
    manual.launch();
    assert!(manual.use_iphone_output().is_err());
    assert!(manual.engine().output_actions.is_empty());
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.use_iphone_output().unwrap();
    core.switch_back_output().unwrap();
    core.resume_streaming().unwrap();
    assert_eq!(core.engine().output_actions, [OutputAction::UseBridge, OutputAction::SwitchBack, OutputAction::Resume]);
}

#[test]
fn a_release_shows_the_resume_button_and_who_took_the_phone() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    {
        let status = &mut core.engine.sender.as_mut().unwrap().status;
        status.released = true;
        status.used_by = Some("Studio".into());
        let output = status.output.as_mut().unwrap();
        output.output_is_ours = true;
        output.default_output_name = Some("iPhone (Mac Audio Bridge)".into());
    }
    let follow = core.state().sender.follow.unwrap();
    assert!(follow.released && follow.output_is_ours);
    assert_eq!(follow.used_by.as_deref(), Some("Studio"));
}

#[test]
fn the_remembered_output_is_saved_from_the_poll_and_at_quit() {
    let (mut core, store) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.engine.sender.as_mut().unwrap().status.output.as_mut().unwrap().remembered = Some(airpods());
    core.state();
    assert_eq!(saved(&store).remembered_output(), Some(airpods()));
    let display = OutputDeviceInfo::new("Display:1", "LG UltraFine", false);
    core.engine.sender.as_mut().unwrap().status.output.as_mut().unwrap().remembered = Some(display.clone());
    core.shutdown();
    assert_eq!(saved(&store).remembered_output(), Some(display), "the last one before the stop");
}

#[test]
fn the_tray_shows_streaming_not_running_in_automatic_mode() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    assert_eq!(core.activity(), (false, false), "waiting for the output is not sending");
    core.engine.sender.as_mut().unwrap().status.streaming_to = Some("iPhone A".into());
    assert_eq!(core.activity(), (true, false));
    assert_eq!(core.engine().bridge_lookups, 1, "the tray's poll looks nothing up");
}

#[test]
fn the_tray_stop_switches_the_output_back_in_automatic_mode() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.start_receiving(None).unwrap();
    core.stop_all();
    assert!(core.engine().output_actions.is_empty(), "not streaming: nothing to switch");
    core.engine.sender.as_mut().unwrap().status.streaming_to = Some("iPhone A".into());
    core.stop_all();
    assert_eq!(core.engine().output_actions, [OutputAction::SwitchBack]);
    assert!(core.engine().sender.is_some(), "the automatic sender keeps waiting");
    assert!(core.engine().receiver.is_none());
    // Manual mode: the sender stops.
    let (mut manual, _) = core_with(BridgeOutput::Missing, Settings::default());
    manual.start_sending(None).unwrap();
    manual.stop_all();
    assert!(manual.engine().sender.is_none());
}

#[test]
fn media_control_restarts_the_automatic_sender() {
    let (mut core, store) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.set_media_control(false).unwrap();
    assert!(!saved(&store).media_control);
    let started = starts(&core);
    assert_eq!(started.len(), 2);
    assert!(started[1].contains("media_control: false") && started[1].contains("follow_output: true"));
}

#[test]
fn a_failed_automatic_start_is_explained_and_not_retried_on_every_poll() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.engine.fail_start = Some("port in use".into());
    core.launch();
    core.state();
    core.state();
    assert_eq!(starts(&core).len(), 1);
    let note = core.state().sender.follow_note.unwrap();
    assert!(note.contains("port in use"), "{note}");
    // Toggling tries again.
    core.engine.fail_start = None;
    core.set_follow_output(false).unwrap();
    let state = core.set_follow_output(true).unwrap();
    assert!(state.sender.follow.is_some());
}

#[test]
fn a_starting_service_is_not_a_missing_driver() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.engine.sender.as_mut().unwrap().status.output = None;
    let follow = core.state().sender.follow.unwrap();
    assert!(follow.driver_installed);
    assert!(!follow.output_is_ours);
}

#[test]
fn a_lost_automatic_sender_is_started_again() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    // The worker's rebuild could not restart it.
    core.engine.sender = None;
    let state = core.state();
    assert_eq!(starts(&core).len(), 2);
    assert!(state.sender.follow.is_some());
    // A second loss whose restart fails is shown, not retried every poll.
    core.engine.sender = None;
    core.engine.fail_start = Some("device busy".into());
    core.state();
    let state = core.state();
    assert_eq!(starts(&core).len(), 3);
    assert!(state.sender.follow_note.is_some_and(|n| n.contains("device busy")));
    assert!(state.sender.follow.is_none());
}

#[test]
fn a_capture_failure_in_automatic_mode_says_what_to_do_there() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.engine.sender.as_mut().unwrap().capture_failed = true;
    let warning = core.state().sender.warning.unwrap();
    assert!(warning.contains("switch the output away"), "{warning}");
}

#[test]
fn turning_automatic_mode_off_on_the_bridge_switches_the_output_back_first() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.engine.sender.as_mut().unwrap().status.output.as_mut().unwrap().output_is_ours = true;
    core.set_follow_output(false).unwrap();
    let calls = &core.engine().calls;
    let switch = calls.iter().position(|c| c == "sender_output_action SwitchBack").expect("switched back");
    let stop = calls.iter().position(|c| c == "stop_sender").expect("stopped");
    assert!(switch < stop, "the switch back goes before the stop: {calls:?}");
}

#[test]
fn the_tray_poll_restarts_a_lost_automatic_sender_with_the_window_closed() {
    let (mut core, _) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    let lookups = core.engine().bridge_lookups;
    core.activity();
    assert_eq!(core.engine().bridge_lookups, lookups, "a running sender costs the poll no device lookup");
    core.engine.sender = None;
    core.activity();
    assert_eq!(starts(&core).len(), 2);
    // A failed restart is not retried on every poll.
    core.engine.sender = None;
    core.engine.fail_start = Some("device busy".into());
    core.activity();
    core.activity();
    assert_eq!(starts(&core).len(), 3);
}

#[test]
fn picking_another_source_in_automatic_mode_streams_it_at_once() {
    let (mut core, store) = core_with(BridgeOutput::Present, Settings::default());
    core.launch();
    core.engine.sender.as_mut().unwrap().status.output.as_mut().unwrap().output_is_ours = true;
    let state = core.set_capture_device(Some("Built-in Microphone".into())).unwrap();
    assert!(!saved(&store).follow_output, "automatic mode is off, and saved");
    assert_eq!(saved(&store).sender_device.as_deref(), Some("Built-in Microphone"));
    assert!(state.sender.running && state.sender.follow.is_none(), "the pick streams, by hand");
    let calls = &core.engine().calls;
    let switch = calls.iter().position(|c| c == "sender_output_action SwitchBack").expect("the output went back");
    let start = calls.iter().rposition(|c| c.starts_with("start_sender")).unwrap();
    assert!(switch < start && calls[start].contains("Built-in Microphone"), "{calls:?}");
}

#[test]
fn a_missing_source_leaves_automatic_mode_on() {
    let store = MemoryStore::default();
    let engine = FakeEngine { bridge: Some(BridgeOutput::Present), missing_device: true, ..FakeEngine::default() };
    let mut core = AppCore::new(engine, store.clone(), FakeLogin::default());
    core.launch();
    assert!(core.set_capture_device(Some("USB Interface".into())).unwrap_err().contains("not available"));
    assert!(core.state().sender.follow.is_some(), "still automatic");
    assert_eq!(starts(&core).len(), 1, "no stop, no restart");
}
