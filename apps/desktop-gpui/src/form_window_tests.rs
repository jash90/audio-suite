//! Headless window tests of the shared area forms, in every look: the
//! demo backend's in-memory apps, handoff and login item (nothing reaches
//! Core Audio, Bluetooth or the login items).

use gpui::{AppContext as _, TestAppContext};
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::command::{Area, Command};
use crate::core::devices_area::HandoffAction;
use crate::core::look_id::LookId;
use crate::core::now_playing::now_playing_vm;
use crate::window_tests::{exists, label, open, run};

#[gpui::test]
fn the_apps_form_mutes_and_resets_an_app(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Apps));
        let card = label(cx, o.window, "app-0").expect("the first app's card");
        assert!(card.starts_with("Music Player: 70 %"), "{card}");
        cx.update_window(o.window, |_, window, cx| {
            assert!(window.try_find_by_label("Music Player volume").is_some(), "the slider has a name");
            window.click("app-0-mute", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(label(cx, o.window, "app-0").unwrap().contains(", muted"), "mute ran in {look:?}");
        cx.update_window(o.window, |_, window, cx| window.click("app-0-reset", cx)).unwrap();
        cx.run_until_parked();
        let card = label(cx, o.window, "app-0").unwrap();
        assert!(card.starts_with("Music Player: 100 %") && !card.contains("muted"), "reset ran in {look:?}: {card}");
        assert!(!exists(cx, o.window, "app-0-reset"), "nothing left to reset");
        // The refused headset app says why.
        assert!(label(cx, o.window, "app-1").unwrap().starts_with("Video Call"));
    }
}

#[gpui::test]
fn pairing_with_a_code_goes_through_the_text_prompt(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Handoff(HandoffAction::SetEnabled(true)));
        run(cx, &o.model, Command::Navigate(Area::Devices));
        assert!(exists(cx, o.window, "mac-0"));
        assert!(!exists(cx, o.window, "mac-1"));
        cx.update_window(o.window, |_, window, cx| window.click("join-0", cx)).unwrap();
        cx.run_until_parked();
        assert!(cx.update_window(o.window, |_, window, cx| window.has_active_dialog(cx)).unwrap(), "the code is asked for in {look:?}");
        cx.update_window(o.window, |_, window, cx| {
            window.input("123456", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!cx.update_window(o.window, |_, window, cx| window.has_active_dialog(cx)).unwrap(), "Enter submits");
        assert_eq!(label(cx, o.window, "mac-1").as_deref().map(|l| l.starts_with("Test Mac (3)")), Some(true), "joined in {look:?}");

        // Forgetting a Mac asks first.
        cx.update_window(o.window, |_, window, cx| window.click("mac-0-forget", cx)).unwrap();
        cx.run_until_parked();
        assert!(cx.update_window(o.window, |_, window, cx| window.has_active_dialog(cx)).unwrap());
        cx.update_window(o.window, |_, window, cx| window.close_all_dialogs(cx)).unwrap();
    }
}

#[gpui::test]
fn bt_idle_and_login_are_switches_in_settings(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Settings));
        let login = o.model.read_with(cx, |m, _| m.snapshot().ui.settings.launch_at_login);
        cx.update_window(o.window, |_, window, cx| window.click("login-switch", cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(o.model.read_with(cx, |m, _| m.snapshot().ui.settings.launch_at_login), !login, "login toggled in {look:?}");

        let idle = o.model.read_with(cx, |m, _| m.snapshot().ui.bluetooth_idle.enabled);
        cx.update_window(o.window, |_, window, cx| window.click("bt-idle-switch", cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(o.model.read_with(cx, |m, _| m.snapshot().ui.bluetooth_idle.enabled), !idle, "BT idle toggled in {look:?}");
        assert!(exists(cx, o.window, "bt-idle-status"));
        // The menu-bar line follows.
        let line = o.model.read_with(cx, |m, _| m.tray().bt_idle_line);
        assert!(line.is_some(), "the demo has a listener, so the tray shows its line");
    }
}

#[gpui::test]
fn now_playing_shows_the_track_while_sending(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Send));
        assert!(!exists(cx, o.window, "form-now-playing"), "nothing plays yet");
        run(cx, &o.model, Command::StartSending);
        let vm = o.model.read_with(cx, |m, _| now_playing_vm(m.snapshot())).expect("the demo plays a track");
        assert_eq!(label(cx, o.window, "form-now-playing"), Some(vm.label()));
        assert!(vm.label().contains("Demo Track"));
    }
}

#[gpui::test]
fn the_now_playing_buttons_drive_this_macs_player(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Send));
        run(cx, &o.model, Command::StartSending);
        cx.update_window(o.window, |_, window, _| {
            for name in ["Previous track", "Pause", "Next track"] {
                assert!(window.try_find_by_label(name).is_some(), "{name} has a name in {look:?}");
            }
        })
        .unwrap();
        let playing = |cx: &mut TestAppContext| o.model.read_with(cx, |m, _| now_playing_vm(m.snapshot()).map(|vm| vm.playing));
        cx.update_window(o.window, |_, window, cx| window.click("now-playing-play-pause", cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(playing(cx), Some(false), "Pause ran in {look:?}");
        cx.update_window(o.window, |_, window, _| assert!(window.try_find_by_label("Play").is_some(), "now it offers Play"))
            .unwrap();
        cx.update_window(o.window, |_, window, cx| window.click("now-playing-next", cx)).unwrap();
        cx.run_until_parked();
        assert!(label(cx, o.window, "form-now-playing").unwrap().contains("Demo Track 2"), "Next ran in {look:?}");
        cx.update_window(o.window, |_, window, cx| window.click("now-playing-previous", cx)).unwrap();
        cx.run_until_parked();
        let card = label(cx, o.window, "form-now-playing").unwrap();
        assert!(card.contains("Demo Track.") && !card.contains("Demo Track 2"), "Previous ran in {look:?}: {card}");
    }
}
